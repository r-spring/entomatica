//! Pull requests and GitHub issues (F176, F191, F199): list, show, create and track PRs/MRs on
//! GitHub (`gh`), GitLab (`glab`), Azure DevOps (`az`) and Bitbucket (REST v2.0 via `curl`),
//! read GitHub issues into task prompts, and detect protected-branch push refusals.
//! Adapted from `src/pr-provider.ts`, `src/github.ts`, `src/pr-board.ts` (r-spring/entomatical at
//! 1a7e7f0, GNU GPL v3). Windowless subprocesses, non-interactive env, Bitbucket creds on stdin.
use crate::program;
use crate::util::{fsx, path as upath};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{ffi::{OsStr, OsString}, fmt, io::{Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::{mpsc, OnceLock}, thread, time::{Duration, Instant}};

const MAX_CAPTURE_BYTES: usize = 16 << 20;
const MAX_BODY_FILE_BYTES: usize = 256 << 10;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);
pub const DEFAULT_LIMIT: u32 = 30;
pub const MAX_LIMIT: u32 = 100;
pub const MAX_PR_COMMENTS: usize = 25;
pub const MAX_ISSUE_COMMENTS: usize = 15;
pub const CONTEXT_MAX_CHARS: usize = 12_000;
pub const BODY_CAP: usize = 20_000;
pub const TASK_BRANCH_PREFIX: &str = "entomatica/";
const COMMENT_CAP: usize = 1_200;
const BITBUCKET_API: &str = "https://api.bitbucket.org/2.0/repositories";
const MAX_CMDLINE_UTF16: usize = 32_000;

macro_rules! argv { ($($e:expr),* $(,)?) => { vec![$($e.to_string()),*] }; }

// --- Hosts and remotes ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Host { Github, Gitlab, Azure, Bitbucket }
struct HostSpec { label: &'static str, short_term: &'static str, term: &'static str, prefix: &'static str, program: &'static str, cli_label: &'static str, auth_hint: &'static str }
const HOST_SPECS: [HostSpec; 4] = [
    HostSpec { label: "GitHub", short_term: "PR", term: "Pull Request", prefix: "#", program: "gh", cli_label: "GitHub CLI (gh)", auth_hint: "Run `gh auth login`." },
    HostSpec { label: "GitLab", short_term: "MR", term: "Merge Request", prefix: "!", program: "glab", cli_label: "GitLab CLI (glab)", auth_hint: "Run `glab auth login`." },
    HostSpec { label: "Azure DevOps", short_term: "PR", term: "Pull Request", prefix: "#", program: "az", cli_label: "Azure CLI (az)", auth_hint: "Run `az login` (and `az extension add --name azure-devops`)." },
    HostSpec { label: "Bitbucket", short_term: "PR", term: "Pull Request", prefix: "#", program: if cfg!(windows) { "curl.exe" } else { "curl" }, cli_label: "curl (for Bitbucket)", auth_hint: "Store a Bitbucket credential for git, or run with BITBUCKET_TOKEN (or BITBUCKET_USERNAME and BITBUCKET_APP_PASSWORD) set, for example through with-secrets." },
];
impl Host {
    fn spec(self) -> &'static HostSpec { &HOST_SPECS[self as usize] }
    pub fn parse(text: &str) -> Option<Host> {
        match text.trim().to_ascii_lowercase().as_str() {
            "github" | "gh" => Some(Self::Github), "gitlab" | "glab" => Some(Self::Gitlab),
            "azure" | "az" | "azure-devops" | "azuredevops" => Some(Self::Azure), "bitbucket" | "bb" => Some(Self::Bitbucket), _ => None,
        }
    }
    pub fn label(self) -> &'static str { self.spec().label }
    pub fn short_term(self) -> &'static str { self.spec().short_term }
    pub fn term(self) -> &'static str { self.spec().term }
    pub fn prefix(self) -> &'static str { self.spec().prefix }
    fn program(self) -> &'static str { self.spec().program }
    fn cli_label(self) -> &'static str { self.spec().cli_label }
    fn auth_hint(self) -> &'static str { self.spec().auth_hint }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    pub host: Host, pub hostname: String, pub name_with_owner: String, pub url: String,
    pub default_branch: String, pub remote: String, pub org: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub project: Option<String>,
    pub repo_name: String,
}

fn valid_hostname(h: &str) -> bool { !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') }
fn split_remote(raw: &str) -> Option<(String, String)> {
    let t = raw.trim();
    if t.is_empty() { return None; }
    if let Some(at) = t.find("://") {
        let scheme = &t[..at];
        if !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) || scheme.eq_ignore_ascii_case("file") { return None; }
        let (auth, path) = t[at + 3..].split_once('/').unwrap_or((&t[at + 3..], ""));
        let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h).split(':').next().unwrap_or("");
        return valid_hostname(host).then(|| (host.to_ascii_lowercase(), path.to_owned()));
    }
    let b = t.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || matches!(b[2], b'\\' | b'/')) { return None; }
    let (before, path) = t.split_once(':')?;
    if before.contains(['/', '\\']) { return None; }
    let host = before.rsplit_once('@').map_or(before, |(_, h)| h);
    valid_hostname(host).then(|| (host.to_ascii_lowercase(), path.to_owned()))
}
fn percent_decode(s: &str) -> String {
    let (bytes, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { out.push(v); i += 3; continue; }
        }
        out.push(bytes[i]); i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() { if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { out.push(b as char); } else { out.push_str(&format!("%{b:02X}")); } }
    out
}

pub fn parse_remote_url(raw: &str, host_override: Option<Host>, remote: &str) -> Option<RepoInfo> {
    let (hostname, path) = split_remote(raw)?;
    let mut path = path.trim_matches('/').to_owned();
    if path.to_ascii_lowercase().ends_with(".git") { path.truncate(path.len() - 4); }
    let path = path.trim_end_matches('/');
    if path.is_empty() { return None; }
    let vs = hostname.ends_with(".visualstudio.com");
    if host_override == Some(Host::Azure) || matches!(hostname.as_str(), "dev.azure.com" | "ssh.dev.azure.com") || vs {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let lower: Vec<String> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
        let (org, project, repo) = if lower.first().map(String::as_str) == Some("v3") && segs.len() == 4 { (segs[1], segs[2], segs[3]) }
        else if vs {
            let org = hostname.strip_suffix(".visualstudio.com").unwrap_or(&hostname);
            let s = if lower.first().map(String::as_str) == Some("defaultcollection") { &segs[1..] } else { &segs[..] };
            match s { [g, r] if g.eq_ignore_ascii_case("_git") => (org, *r, *r), [p, g, r] if g.eq_ignore_ascii_case("_git") => (org, *p, *r), _ => return None }
        } else {
            match (lower.iter().position(|s| s == "_git"), segs.as_slice()) {
                (Some(2), [o, p, _, r]) => (*o, *p, *r), (Some(1), [o, _, r]) => (*o, *r, *r),
                (None, s) if s.len() >= 2 => (s[0], s[s.len() - 2], s[s.len() - 1]), _ => return None,
            }
        };
        let (org, project, repo) = (percent_decode(org), percent_decode(project), percent_decode(repo));
        if org.is_empty() || project.is_empty() || repo.is_empty() { return None; }
        return Some(RepoInfo {
            host: Host::Azure, hostname: "dev.azure.com".to_owned(), name_with_owner: format!("{org}/{project}/{repo}"),
            url: format!("https://dev.azure.com/{}/{}/_git/{}", percent_encode(&org), percent_encode(&project), percent_encode(&repo)),
            default_branch: "main".to_owned(), remote: remote.to_owned(), org, project: Some(project), repo_name: repo,
        });
    }
    let named = |w: &str| hostname.starts_with(&format!("{w}.")) || hostname.contains(&format!(".{w}."));
    let host = match host_override { Some(h) => h, None if named("github") => Host::Github, None if named("gitlab") => Host::Gitlab, None if is_bitbucket_cloud(&hostname) => Host::Bitbucket, None => return None };
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 { return None; }
    let (repo, org, hostname) = (parts[parts.len() - 1].to_owned(), parts[..parts.len() - 1].join("/"), if hostname == "ssh.github.com" { "github.com".to_owned() } else { hostname });
    Some(RepoInfo { host, name_with_owner: format!("{org}/{repo}"), url: format!("https://{hostname}/{org}/{repo}"), hostname, default_branch: "main".to_owned(), remote: remote.to_owned(), org, project: None, repo_name: repo })
}

pub fn parse_pr_number_from_url(url: &str) -> Option<u64> {
    let lower = url.to_ascii_lowercase();
    for marker in ["/-/merge_requests/", "/pullrequest/", "/pull-requests/", "/pull/"] {
        if let Some(at) = lower.rfind(marker) {
            let tail = &url[at + marker.len()..];
            let end = tail.bytes().take_while(u8::is_ascii_digit).count();
            if end > 0 && (tail[end..].is_empty() || tail[end..].starts_with(['/', '?', '#'])) {
                return tail[..end].parse().ok().filter(|&n| n > 0);
            }
        }
    }
    None
}
// --- F191: protected-branch push refusal ---
pub fn is_protected_branch_push_error(stderr: &str) -> bool {
    let t = stderr.to_ascii_lowercase();
    const NOT_THIS: &[&str] = &["denycurrentbranch", "branch is currently checked out", "secret scanning", "push protection", "cannot contain secrets", "push declined due to repository rule violations: secret", "gh009", "gh001", "gh007", "private email", "large files", "file size limit", "shallow update", "update workflow", "workflow scope", "git lfs", "lfs error"];
    if NOT_THIS.iter().any(|m| t.contains(m)) { return false; }
    const PROTECTED: &[&str] = &["gh006", "gh013", "protected branch", "protected branches", "tf402455", "you must use a pull request", "must be made through a pull request", "changes must be made through a pull request", "branch permissions", "you can't push to", "not allowed to push code to protected", "not allowed to force push code to a protected", "pre-receive hook declined"];
    PROTECTED.iter().any(|m| t.contains(m))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSuggestion { pub kind: &'static str, pub remote: String, pub target: String, pub branch: String, pub message: String, pub commands: Vec<String> }
impl PushSuggestion {
    pub fn text(&self) -> String { format!("{}\n  {}", self.message, self.commands.join("\n  ")) }
    pub fn json(&self) -> Value { serde_json::to_value(self).unwrap_or(Value::Null) }
}

fn shell_arg(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@+".contains(c)) { arg.to_owned() } else { format!("'{}'", arg.replace('\'', "'\"'\"'")) }
}

pub fn protected_branch_suggestion(remote: &str, target: &str, branch: &str) -> PushSuggestion {
    let target = target.strip_prefix("refs/heads/").unwrap_or(target).to_owned();
    let (qr, qb, qt) = (shell_arg(remote), shell_arg(branch), shell_arg(&target));
    let (tail, commands) = if branch == target {
        ("Create a branch first, push it, and open a pull request:", argv!["git checkout -b <branch>", format!("git push -u {qr} <branch>"), format!("entomatica pr create --head <branch> --base {qt}")])
    } else {
        ("Push the task's branch and open one with:", argv![format!("git push -u {qr} {qb}"), format!("entomatica pr create --head {qb} --base {qt}")])
    };
    PushSuggestion {
        kind: "protected-branch", commands, remote: remote.to_owned(), branch: branch.to_owned(),
        message: format!("{remote} refused the push to {remote}/{target}: the branch is protected, so the work goes in through a pull request. Nothing was pushed. {tail}"),
        target,
    }
}

// --- Errors & subprocesses ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKind { NotInstalled, NotAuthenticated, NotSupportedRepo, Timeout, Unknown }
#[derive(Clone, Debug)]
pub struct PrError { pub kind: ErrorKind, pub message: String }
impl fmt::Display for PrError { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.message) } }
impl std::error::Error for PrError {}
fn pr_error(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error { anyhow::Error::new(PrError { kind, message: message.into() }) }
pub fn error_kind(error: &anyhow::Error) -> ErrorKind { error.downcast_ref::<PrError>().map_or(ErrorKind::Unknown, |e| e.kind) }

pub fn classify(host: Host, said: &str) -> PrError {
    let (t, label) = (said.to_ascii_lowercase(), host.cli_label());
    let has = |w: &[&str]| w.iter().any(|x| t.contains(x));
    if has(&["not recognized as an internal or external command", "command not found", "no such file or directory", "enoent"]) {
        PrError { kind: ErrorKind::NotInstalled, message: format!("{label} is not installed or not on PATH.") }
    } else if t.contains("timed out") {
        PrError { kind: ErrorKind::Timeout, message: format!("{label} timed out.") }
    } else if has(&["not logged into", "gh auth login", "glab auth login", "az login", "to get started with github cli", "authentication failed", "http 401", "401 unauthorized", "bad credentials", "must authenticate", "no oauth token", "no token provided", "invalid_token"]) {
        PrError { kind: ErrorKind::NotAuthenticated, message: format!("{label} is not signed in. {}", host.auth_hint()) }
    } else if t.contains("azure-devops") && (t.contains("not installed") || t.contains("az extension add")) {
        PrError { kind: ErrorKind::NotInstalled, message: "The Azure CLI azure-devops extension is not installed. Run `az extension add --name azure-devops`.".to_owned() }
    } else if has(&["not a git repository", "none of the git remotes", "no git remotes found", "could not determine base repository", "could not resolve to a repository"]) {
        PrError { kind: ErrorKind::NotSupportedRepo, message: "This folder is not connected to a supported Git remote.".to_owned() }
    } else {
        PrError { kind: ErrorKind::Unknown, message: said.lines().map(str::trim).find(|l| !l.is_empty()).map_or_else(|| format!("{label} failed."), |l| format!("{label}: {l}")) }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Tools { pub git: Option<PathBuf>, pub gh: Option<PathBuf>, pub glab: Option<PathBuf>, pub az: Option<PathBuf>, pub curl: Option<PathBuf> }
impl Tools {
    fn find_bin(given: &Option<PathBuf>, fallback: &str, label: &str) -> Result<PathBuf> {
        let name = given.as_ref().map_or_else(|| OsString::from(fallback), |p| p.as_os_str().to_owned());
        program::find(&name).map_err(|_| pr_error(ErrorKind::NotInstalled, format!("{label} is not installed or not on PATH.")))
    }
    fn for_host(&self, host: Host) -> Result<PathBuf> {
        Self::find_bin(match host { Host::Github => &self.gh, Host::Gitlab => &self.glab, Host::Azure => &self.az, Host::Bitbucket => &self.curl }, host.program(), host.cli_label())
    }
    fn git(&self) -> Result<PathBuf> { Self::find_bin(&self.git, "git", "git") }
}

#[derive(Debug)]
pub struct Ran { pub ok: bool, pub code: Option<i32>, pub stdout: String, pub stderr: String, pub timed_out: bool }

fn resolve_command(program: &Path, args: &[String]) -> Result<(PathBuf, Vec<String>)> {
    let batch = cfg!(windows) && program.extension().and_then(OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !batch { return Ok((program.to_owned(), args.to_vec())); }
    if program.file_stem().and_then(OsStr::to_str).is_some_and(|s| s.eq_ignore_ascii_case("az")) {
        if let Some(py) = program.parent().and_then(Path::parent).map(|d| d.join("python.exe")).filter(|p| p.is_file()) {
            let mut all = argv!["-IBm", "azure.cli"];
            all.extend(args.iter().cloned());
            return Ok((py, all));
        }
    }
    let (file, all) = program::line(program, args)?;
    Ok((PathBuf::from(file), all))
}

pub fn run_captured(program: &Path, args: &[String], cwd: &Path, input: Option<&[u8]>, timeout: Duration) -> Result<Ran> {
    let (file, all) = resolve_command(program, args)?;
    let mut cmd = Command::new(&file);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    program::windowless(&mut cmd).args(&all).current_dir(cwd)
        .envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("GLAB_NO_PROMPT", "1"), ("NO_PROMPT", "1"), ("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never"), ("NO_COLOR", "1"), ("AZURE_CORE_ONLY_SHOW_ERRORS", "true"), ("AZURE_CORE_NO_COLOR", "true")])
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Scrub inherited GIT_* overrides and Bitbucket credential env vars from child CLIs.
    for k in [
        "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD", "BITBUCKET_USERNAME",
    ] {
        cmd.env_remove(k);
    }
    let mut child = cmd.spawn().with_context(|| format!("Could not start {}", file.display()))?;
    let (in_tx, in_rx) = mpsc::channel::<()>();
    let has_writer = match (child.stdin.take(), input) {
        (Some(mut s), Some(b)) => {
            let b = b.to_vec();
            thread::spawn(move || { let _ = s.write_all(&b); let _ = s.flush(); let _ = in_tx.send(()); });
            true
        }
        _ => { drop(in_tx); false }
    };
    fn drain<R: Read + Send + 'static>(r: Option<R>) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = (&mut r).take((MAX_CAPTURE_BYTES as u64).saturating_add(1)).read_to_end(&mut buf);
                if buf.len() > MAX_CAPTURE_BYTES {
                    buf.truncate(MAX_CAPTURE_BYTES);
                    let mut sink = [0u8; 4096];
                    while matches!(r.read(&mut sink), Ok(n) if n > 0) {}
                }
            }
            let _ = tx.send(buf);
        });
        rx
    }
    let (out_rx, err_rx, deadline, mut timed_out) = (drain(child.stdout.take()), drain(child.stderr.take()), Instant::now() + timeout, false);
    let status = loop {
        if let Some(st) = child.try_wait()? { break st; }
        if Instant::now() >= deadline { timed_out = true; program::end_tree(&mut child, true); break child.wait()?; }
        thread::sleep(Duration::from_millis(15));
    };
    let drain_wait = Duration::from_secs(5);
    if has_writer { let _ = in_rx.recv_timeout(drain_wait); }
    let stdout_bytes = out_rx.recv_timeout(drain_wait).unwrap_or_default();
    let stderr_bytes = err_rx.recv_timeout(drain_wait).unwrap_or_default();
    Ok(Ran {
        ok: status.success() && !timed_out, code: status.code(), timed_out,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

pub fn curl_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() { match c { '\\' => out.push_str("\\\\"), '"' => out.push_str("\\\""), '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"), c => out.push(c) } }
    out.push('"');
    out
}
#[derive(Clone)]
pub struct Secret(String);
impl Secret {
    pub fn new(raw: impl Into<String>) -> Option<Secret> { let s = raw.into().trim().to_owned(); (!s.is_empty() && !s.contains(['\n', '\r'])).then_some(Secret(s)) }
    fn expose(&self) -> &str { &self.0 }
}
impl fmt::Debug for Secret { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("[redacted]") } }
#[derive(Clone, Debug)]
pub enum BitbucketAuth { Bearer(Secret), Basic { user: String, password: Secret } }
impl BitbucketAuth {
    pub fn from_env() -> Option<BitbucketAuth> {
        if let Some(t) = std::env::var("BITBUCKET_TOKEN").ok().and_then(Secret::new) { return Some(Self::Bearer(t)); }
        let user = std::env::var("BITBUCKET_USERNAME").ok().filter(|u| !u.trim().is_empty())?;
        Some(Self::Basic { user: user.trim().to_owned(), password: std::env::var("BITBUCKET_APP_PASSWORD").ok().and_then(Secret::new)? })
    }
    fn secret(&self) -> &str { match self { Self::Bearer(s) => s.expose(), Self::Basic { password, .. } => password.expose() } }
    fn config_lines(&self) -> String {
        match self {
            Self::Bearer(t) => format!("header = {}\n", curl_quote(&format!("Authorization: Bearer {}", t.expose()))),
            Self::Basic { user, password } => format!("user = {}\n", curl_quote(&format!("{user}:{}", password.expose()))),
        }
    }
}
fn bitbucket_said(text: &str, secret: Option<&str>) -> String { cap_chars(&redact(text.trim(), secret), 200) }
fn redact(text: &str, secret: Option<&str>) -> String { match secret { Some(s) if s.len() >= 4 => text.replace(s, "[redacted]"), _ => text.to_owned() } }

// --- Data models & normalizers ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check { pub name: String, pub status: String, #[serde(skip_serializing_if = "Option::is_none")] pub url: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub detail: Option<String> }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment { pub author: String, pub body: String, #[serde(skip_serializing_if = "Option::is_none")] pub created_at: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub path: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub line: Option<u64> }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review { pub author: String, pub state: String, pub body: String }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSummary {
    pub host: Host, pub number: u64, pub title: String, pub url: String, pub state: String,
    pub is_draft: bool, pub author: String, pub head_ref_name: String, pub base_ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub updated_at: Option<String>,
    pub review_decision: String, pub checks_state: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub checks_summary: Option<String>,
    pub mergeable: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub comment_count: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDetail { #[serde(flatten)] pub summary: PrSummary, pub body: String, pub comments: Vec<Comment>, pub reviews: Vec<Review>, pub checks: Vec<Check>, pub files: Vec<String> }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSummary { pub number: u64, pub title: String, pub url: String, pub state: String, pub labels: Vec<String>, #[serde(skip_serializing_if = "Option::is_none")] pub updated_at: Option<String> }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetail { #[serde(flatten)] pub summary: IssueSummary, pub body: String, pub comments: Vec<Comment>, pub total_comments: usize }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedPr { pub host: Host, pub url: String, #[serde(skip_serializing_if = "Option::is_none")] pub number: Option<u64>, pub existing: bool, pub pushed: bool }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit { pub sha: String, pub subject: String }
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub repo: RepoInfo, pub head: String, pub base: String, pub base_choices: Vec<String>,
    pub commits: Vec<Commit>, pub commit_count: usize, pub pushed: bool, pub unpushed_count: usize,
    pub warnings: Vec<String>, #[serde(skip_serializing_if = "Option::is_none")] pub existing_pr: Option<PrSummary>,
    pub proposed_title: String, pub proposed_body: String,
}
#[derive(Clone, Debug, Default)]
pub struct ListOptions { pub state: String, pub limit: u32, pub search: String }
#[derive(Clone, Debug, Default)]
pub struct CreateOptions { pub head: String, pub base: Option<String>, pub title: String, pub body: String, pub draft: bool, pub push: bool }

fn text_at(v: &Value, k: &str) -> String { match v.get(k) { Some(Value::String(s)) => s.clone(), Some(Value::Number(n)) => n.to_string(), _ => String::new() } }
fn opt_text(v: &Value, k: &str) -> Option<String> { v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned) }
fn num_at(v: &Value, k: &str) -> Option<u64> { match v.get(k) { Some(Value::Number(n)) => n.as_u64(), Some(Value::String(s)) => s.trim().parse().ok(), _ => None } }
fn bool_at(v: &Value, k: &str) -> bool { v.get(k).and_then(Value::as_bool).unwrap_or(false) }
fn list_at<'a>(v: &'a Value, k: &str) -> &'a [Value] { v.get(k).and_then(Value::as_array).map_or(&[], Vec::as_slice) }
fn tail_slice<T>(s: &[T], max: usize) -> &[T] { &s[s.len().saturating_sub(max)..] }

pub fn pick_author(raw: Option<&Value>) -> String {
    match raw {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        Some(o @ Value::Object(_)) => ["login", "username", "displayName", "display_name", "nickname", "name", "uniqueName"].iter().find_map(|k| opt_text(o, k)).unwrap_or_else(|| "someone".to_owned()),
        _ => "someone".to_owned(),
    }
}
fn summarize_checks(checks: &[Check]) -> (String, Option<String>) {
    if checks.is_empty() { return ("NONE".to_owned(), None); }
    let count = |s: &str| checks.iter().filter(|c| c.status == s).count();
    let (failed, pending, passed, n) = (count("FAILURE"), count("PENDING"), count("SUCCESS"), checks.len());
    if failed > 0 { ("FAILURE".to_owned(), Some(format!("{failed} failed, {passed}/{n} passed"))) }
    else if pending > 0 { ("PENDING".to_owned(), Some(format!("{pending} running, {passed}/{n} passed"))) }
    else { ("SUCCESS".to_owned(), Some(format!("{passed}/{n} passed"))) }
}
fn gh_check(raw: &Value) -> Check {
    let status = opt_text(raw, "status").or_else(|| opt_text(raw, "state")).unwrap_or_default().to_ascii_uppercase();
    let conc = text_at(raw, "conclusion").to_ascii_uppercase();
    let norm = if conc == "SUCCESS" || status == "SUCCESS" { "SUCCESS" }
        else if matches!(conc.as_str(), "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE") || matches!(status.as_str(), "FAILURE" | "ERROR") { "FAILURE" }
        else if matches!(conc.as_str(), "SKIPPED" | "NEUTRAL" | "STALE") { "NEUTRAL" } else { "PENDING" };
    let name = ["name", "context", "workflowName"].iter().find_map(|k| opt_text(raw, k)).unwrap_or_else(|| "check".to_owned());
    let detail = if !conc.is_empty() { Some(conc.to_ascii_lowercase()) } else if !status.is_empty() { Some(status.to_ascii_lowercase()) } else { None };
    Check { name, status: norm.to_owned(), url: opt_text(raw, "detailsUrl").or_else(|| opt_text(raw, "targetUrl")), detail }
}
fn pr_state(s: &str) -> String {
    match s.to_ascii_uppercase().as_str() { "MERGED" | "COMPLETED" => "MERGED", "CLOSED" | "ABANDONED" | "DECLINED" | "SUPERSEDED" => "CLOSED", _ => "OPEN" }.to_owned()
}
fn normalize_github_full(raw: &Value) -> (PrSummary, Vec<Check>) {
    let checks: Vec<Check> = list_at(raw, "statusCheckRollup").iter().map(gh_check).collect();
    let (checks_state, checks_summary) = summarize_checks(&checks);
    let (decision, m) = (text_at(raw, "reviewDecision").to_ascii_uppercase(), text_at(raw, "mergeable").to_ascii_uppercase());
    let comment_count = match raw.get("comments") { Some(Value::Array(a)) => Some(a.len() as u64), Some(o @ Value::Object(_)) => num_at(o, "totalCount"), _ => None };
    let summary = PrSummary {
        host: Host::Github, number: num_at(raw, "number").unwrap_or(0), title: text_at(raw, "title"), url: text_at(raw, "url"),
        state: pr_state(&text_at(raw, "state")), is_draft: bool_at(raw, "isDraft"), author: pick_author(raw.get("author")),
        head_ref_name: text_at(raw, "headRefName"), base_ref_name: text_at(raw, "baseRefName"), updated_at: opt_text(raw, "updatedAt"),
        review_decision: if matches!(decision.as_str(), "APPROVED" | "CHANGES_REQUESTED" | "REVIEW_REQUIRED") { decision } else { String::new() },
        checks_state, checks_summary, mergeable: if matches!(m.as_str(), "MERGEABLE" | "CONFLICTING") { m } else { "UNKNOWN".to_owned() }, comment_count,
    };
    (summary, checks)
}
pub fn normalize_github(raw: &Value) -> PrSummary { normalize_github_full(raw).0 }
fn gitlab_pipeline(raw: &Value) -> (String, Option<String>, Vec<Check>) {
    let Some(pipe) = raw.get("head_pipeline").filter(|p| p.is_object()).or_else(|| raw.get("pipeline").filter(|p| p.is_object())) else { return ("NONE".to_owned(), None, Vec::new()); };
    let s = text_at(pipe, "status").to_ascii_lowercase();
    let status = match s.as_str() { "success" => "SUCCESS", "failed" | "canceled" | "cancelled" => "FAILURE", "running" | "pending" | "created" | "preparing" | "waiting_for_resource" => "PENDING", _ => "NEUTRAL" };
    let id = text_at(pipe, "id");
    let name = if id.is_empty() { "Pipeline".to_owned() } else { format!("Pipeline #{id}") };
    ((if status == "NEUTRAL" { "NONE" } else { status }).to_owned(), Some(format!("Pipeline {}", if s.is_empty() { "unknown" } else { s.as_str() })), vec![Check { name, status: status.to_owned(), url: opt_text(pipe, "web_url"), detail: Some(s) }])
}
fn normalize_gitlab_full(raw: &Value) -> (PrSummary, Vec<Check>) {
    let ms = opt_text(raw, "detailed_merge_status").unwrap_or_else(|| text_at(raw, "merge_status")).to_ascii_lowercase();
    let (checks_state, checks_summary, checks) = gitlab_pipeline(raw);
    let title = text_at(raw, "title");
    let lt = title.to_ascii_lowercase();
    let summary = PrSummary {
        host: Host::Gitlab, number: num_at(raw, "iid").or_else(|| num_at(raw, "number")).unwrap_or(0),
        url: opt_text(raw, "web_url").unwrap_or_else(|| text_at(raw, "url")),
        state: pr_state(&text_at(raw, "state")),
        is_draft: bool_at(raw, "draft") || bool_at(raw, "work_in_progress") || lt.starts_with("draft:") || lt.starts_with("wip:"),
        title, author: pick_author(raw.get("author")), head_ref_name: text_at(raw, "source_branch"), base_ref_name: text_at(raw, "target_branch"),
        updated_at: opt_text(raw, "updated_at"),
        review_decision: if bool_at(raw, "approved") { "APPROVED" } else if ms == "not_approved" { "REVIEW_REQUIRED" } else { "" }.to_owned(),
        checks_state, checks_summary,
        mergeable: if bool_at(raw, "has_conflicts") || ms.contains("conflict") { "CONFLICTING" } else if matches!(ms.as_str(), "mergeable" | "can_be_merged") { "MERGEABLE" } else { "UNKNOWN" }.to_owned(),
        comment_count: num_at(raw, "user_notes_count"),
    };
    (summary, checks)
}
pub fn normalize_gitlab(raw: &Value) -> PrSummary { normalize_gitlab_full(raw).0 }
pub fn normalize_azure(raw: &Value, repo: &RepoInfo) -> PrSummary {
    let number = num_at(raw, "pullRequestId").or_else(|| num_at(raw, "number")).unwrap_or(0);
    let votes: Vec<i64> = list_at(raw, "reviewers").iter().map(|r| r.get("vote").and_then(Value::as_i64).unwrap_or(0)).collect();
    let branch = |k| { let s = text_at(raw, k); s.strip_prefix("refs/heads/").unwrap_or(&s).to_owned() };
    PrSummary {
        host: Host::Azure, number, title: text_at(raw, "title"), url: format!("{}/pullrequest/{number}", repo.url),
        state: pr_state(&text_at(raw, "status")), is_draft: bool_at(raw, "isDraft"), author: pick_author(raw.get("createdBy")),
        head_ref_name: branch("sourceRefName"), base_ref_name: branch("targetRefName"), updated_at: opt_text(raw, "creationDate"),
        review_decision: if votes.iter().any(|&v| v <= -5) { "CHANGES_REQUESTED" } else if votes.iter().any(|&v| v >= 5) { "APPROVED" } else if !votes.is_empty() { "REVIEW_REQUIRED" } else { "" }.to_owned(),
        checks_state: "NONE".to_owned(), checks_summary: None,
        mergeable: match text_at(raw, "mergeStatus").to_ascii_lowercase().as_str() { "conflicts" => "CONFLICTING", "succeeded" => "MERGEABLE", _ => "UNKNOWN" }.to_owned(),
        comment_count: None,
    }
}
pub fn normalize_bitbucket(raw: &Value) -> PrSummary {
    let (parts, ptr) = (list_at(raw, "participants"), |p| raw.pointer(p).and_then(Value::as_str).unwrap_or("").to_owned());
    PrSummary {
        host: Host::Bitbucket, number: num_at(raw, "id").unwrap_or(0), title: text_at(raw, "title"), url: ptr("/links/html/href"),
        state: pr_state(&text_at(raw, "state")), is_draft: bool_at(raw, "draft"), author: pick_author(raw.get("author")),
        head_ref_name: ptr("/source/branch/name"), base_ref_name: ptr("/destination/branch/name"), updated_at: opt_text(raw, "updated_on"),
        review_decision: if parts.iter().any(|p| text_at(p, "state").eq_ignore_ascii_case("changes_requested")) { "CHANGES_REQUESTED" } else if parts.iter().any(|p| bool_at(p, "approved")) { "APPROVED" } else { "" }.to_owned(),
        checks_state: "NONE".to_owned(), checks_summary: None, mergeable: "UNKNOWN".to_owned(), comment_count: num_at(raw, "comment_count"),
    }
}

fn issue_summary(raw: &Value) -> IssueSummary {
    let labels = list_at(raw, "labels").iter().filter_map(|l| match l { Value::String(s) => Some(s.trim().to_owned()), o => opt_text(o, "name") }).filter(|s| !s.is_empty()).collect();
    IssueSummary { number: num_at(raw, "number").unwrap_or(0), title: text_at(raw, "title"), url: text_at(raw, "url"), state: text_at(raw, "state"), labels, updated_at: opt_text(raw, "updatedAt") }
}
fn comment_of(c: &Value, author_key: &str, time_key: &str) -> Comment {
    Comment { author: pick_author(c.get(author_key)), body: text_at(c, "body").trim().to_owned(), created_at: opt_text(c, time_key), path: None, line: None }
}
pub fn url_from_output(stdout: &str, marker: &str) -> String {
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let link = |l: &&&str| (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace);
    lines.iter().rev().filter(link).find(|l| l.to_ascii_lowercase().contains(marker)).or_else(|| lines.iter().rev().find(link)).map(|l| (**l).to_owned()).unwrap_or_default()
}
fn parse_json(raw: &str, ctx: &str, host: Host) -> Result<Value> {
    serde_json::from_str(raw.trim()).map_err(|_| pr_error(ErrorKind::Unknown, format!("{} returned something that is not JSON for {ctx}.", host.label())))
}
fn clamp_limit(limit: u32) -> u32 { if limit == 0 { DEFAULT_LIMIT } else { limit.min(MAX_LIMIT) } }
fn cap_chars(text: &str, max: usize) -> String { match text.char_indices().nth(max) { Some((at, _)) => text[..at].to_owned(), None => text.to_owned() } }
fn is_bitbucket_cloud(h: &str) -> bool { let h = h.trim().to_ascii_lowercase(); h == "bitbucket.org" || h.ends_with(".bitbucket.org") }

/// Whether a GitHub pull request comes from this owner's copy of the repository. GitHub finds them by the
/// branch's name alone, and everybody's task branches are called entomatica/N.
fn from_owner(raw: &Value, owner: &str) -> bool {
    raw["headRepositoryOwner"]["login"].as_str().is_none_or(|l| l.is_empty() || l.eq_ignore_ascii_case(owner))
}
fn pick_branch_pr(prs: Vec<PrSummary>, branch: &str) -> Option<PrSummary> {
    let mine: Vec<PrSummary> = prs.into_iter().filter(|p| p.number > 0 && (p.head_ref_name.is_empty() || p.head_ref_name == branch)).collect();
    mine.iter().find(|p| p.state == "OPEN").cloned().or_else(|| mine.into_iter().next())
}
fn filter_search(prs: Vec<PrSummary>, search: &str) -> Vec<PrSummary> {
    let q = search.trim().to_lowercase();
    if q.is_empty() { return prs; }
    let n = q.trim_start_matches(['#', '!']);
    prs.into_iter().filter(|p| p.title.to_lowercase().contains(&q) || p.head_ref_name.to_lowercase().contains(&q) || p.number.to_string() == n).collect()
}

pub fn estimate_utf16_cmdline_len(args: &[String], program_overhead: usize) -> usize {
    let mut total = program_overhead;
    for arg in args {
        let quotes = arg.is_empty() || arg.chars().any(|c| matches!(c, ' ' | '\t' | '"'));
        total += 1 + if quotes { 2 } else { 0 };
        let mut bs = 0usize;
        for c in arg.chars() { match c { '\\' => { bs += 1; total += 1; } '"' => { total += bs + 2; bs = 0; } _ => { bs = 0; total += c.len_utf16(); } } }
        if quotes { total += bs; }
    }
    total
}

fn check_cmdline_budget(host: Host, body: &str, args: &[String]) -> Result<()> {
    let body_chars = body.chars().count();
    ensure!(body_chars <= BODY_CAP, "{} takes the pull request description on the command line (max {BODY_CAP} characters; got {body_chars}). Shorten it instead of truncating.", host.cli_label());
    let est = estimate_utf16_cmdline_len(args, if host == Host::Azure { 512 } else { 320 });
    ensure!(est <= MAX_CMDLINE_UTF16, "{} command line is too long for Windows (estimated {est} UTF-16 units, limit {MAX_CMDLINE_UTF16}). Shorten the title or description.", host.cli_label());
    Ok(())
}

// --- Client ---

pub struct Client {
    pub project: PathBuf, pub repo: RepoInfo, tools: Tools, timeout: Duration,
    auth: Option<BitbucketAuth>, resolved_auth: OnceLock<Option<BitbucketAuth>>,
}

impl Client {
    const GH_LIST_FIELDS: &'static str = "number,title,url,state,isDraft,author,headRefName,baseRefName,updatedAt,reviewDecision,statusCheckRollup,mergeable";

    pub fn new(project: &Path, repo: RepoInfo, tools: Tools) -> Client {
        Client { project: project.to_owned(), repo, tools, timeout: DEFAULT_TIMEOUT, auth: None, resolved_auth: OnceLock::new() }
    }

    pub fn detect(project: &Path, remote: &str, host_override: Option<Host>, tools: Tools) -> Result<Client> {
        ensure!(!remote.is_empty() && !remote.starts_with('-'), "Name a remote");
        let git = tools.git()?;
        let ran = run_captured(&git, &argv!["remote", "get-url", "--", remote], project, None, Duration::from_secs(10))?;
        if !ran.ok {
            let msg = if ran.stderr.to_ascii_lowercase().contains("not a git repository") { "This folder is not a Git repository.".to_owned() } else { format!("This folder has no Git remote named {remote}.") };
            return Err(pr_error(ErrorKind::NotSupportedRepo, msg));
        }
        let mut repo = parse_remote_url(ran.stdout.trim(), host_override, remote).ok_or_else(|| {
            pr_error(ErrorKind::NotSupportedRepo, format!("The remote {remote} is not on GitHub, GitLab, Azure DevOps or Bitbucket. Give --host for a self-hosted GitHub or GitLab."))
        })?;
        if let Ok(head) = run_captured(&git, &argv!["symbolic-ref", "--short", format!("refs/remotes/{remote}/HEAD")], project, None, Duration::from_secs(10)) {
            if let Some(name) = head.stdout.trim().strip_prefix(&format!("{remote}/")).filter(|n| head.ok && !n.is_empty()) { repo.default_branch = name.to_owned(); }
        }
        Ok(Client::new(project, repo, tools))
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Client { self.timeout = timeout; self }
    pub fn with_bitbucket_auth(mut self, auth: BitbucketAuth) -> Client { self.auth = Some(auth); self.resolved_auth = OnceLock::new(); self }
    fn host(&self) -> Host { self.repo.host }
    /// GitHub's runs for pushes to `branch`, newest first. Reads only. None where the remote is not GitHub.
    pub fn push_runs(&self, branch: &str) -> Result<Option<Value>> {
        if self.host() != Host::Github { return Ok(None); }
        let said = self.cli(&argv!["run", "list", format!("--branch={branch}"), "--event=push", "--limit=200", "--json=headSha,status,conclusion"], None)?;
        Ok(Some(parse_json(&said, "gh run list", Host::Github)?))
    }
    fn cli(&self, args: &[String], input: Option<&[u8]>) -> Result<String> {
        let host = self.host();
        // Where there are several remotes these choose one by themselves: the one that was named is it.
        // Not for origin: from a fork, they go to the repository it came from, as they should.
        let mut args = args.to_vec();
        if self.repo.remote != "origin" {
            match host {
                Host::Github => args.push(format!("--repo={}/{}", if self.repo.hostname.is_empty() { "github.com" } else { &self.repo.hostname }, self.repo.name_with_owner)),
                Host::Gitlab => args.push(format!("--repo={}", self.repo.url)),
                Host::Azure | Host::Bitbucket => {}
            }
        }
        let ran = run_captured(&self.tools.for_host(host)?, &args, &self.project, input, self.timeout)?;
        if ran.timed_out { return Err(pr_error(ErrorKind::Timeout, format!("{} timed out after {}s.", host.cli_label(), self.timeout.as_secs()))); }
        if !ran.ok { return Err(anyhow::Error::new(classify(host, if ran.stderr.trim().is_empty() { &ran.stdout } else { &ran.stderr }))); }
        Ok(ran.stdout)
    }
    fn cli_json(&self, args: &[String], context: &str, empty: &str) -> Result<Value> {
        let out = self.cli(args, None)?;
        parse_json(if out.trim().is_empty() { empty } else { &out }, context, self.host())
    }
    fn git(&self, args: &[&str]) -> Result<Ran> { run_captured(&self.tools.git()?, &args.iter().map(|&s| s.to_owned()).collect::<Vec<_>>(), &self.project, None, self.timeout) }
    fn git_text(&self, args: &[&str]) -> Option<String> { self.git(args).ok().filter(|r| r.ok).map(|r| r.stdout.trim().to_owned()) }

    fn git_credential(&self) -> Option<BitbucketAuth> {
        let host = if self.repo.hostname.is_empty() { "bitbucket.org" } else { self.repo.hostname.as_str() };
        let ran = run_captured(&self.tools.git().ok()?, &argv!["credential", "fill"], &self.project, Some(format!("protocol=https\nhost={host}\n\n").as_bytes()), Duration::from_secs(5)).ok()?;
        if !ran.ok { return None; }
        let (mut user, mut pass) = (String::new(), None);
        for line in ran.stdout.lines() {
            if let Some(u) = line.strip_prefix("username=") { user = u.to_owned(); } else if let Some(p) = line.strip_prefix("password=") { pass = Secret::new(p); }
        }
        Some(BitbucketAuth::Basic { user: (!user.is_empty()).then_some(user)?, password: pass? })
    }
    fn bitbucket_auth(&self) -> Option<&BitbucketAuth> {
        self.resolved_auth.get_or_init(|| self.auth.clone().or_else(BitbucketAuth::from_env).or_else(|| self.git_credential())).as_ref()
    }
    fn require_bitbucket_cloud(&self) -> Result<()> {
        if !is_bitbucket_cloud(&self.repo.hostname) {
            return Err(pr_error(ErrorKind::NotSupportedRepo, format!("Only Bitbucket Cloud (bitbucket.org) is supported; refusing to send credentials for {} to api.bitbucket.org.", self.repo.hostname)));
        }
        Ok(())
    }

    fn bitbucket(&self, method: &str, api_path: &str, body: Option<&Value>) -> Result<Value> {
        self.require_bitbucket_cloud()?;
        let bad_seg = |s: &str| s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\']);
        ensure!(
            !bad_seg(&self.repo.org) && !bad_seg(&self.repo.repo_name),
            "Invalid Bitbucket repository path {}/{}", self.repo.org, self.repo.repo_name
        );
        let (curl, auth) = (self.tools.for_host(Host::Bitbucket)?, self.bitbucket_auth());
        let url = format!("{BITBUCKET_API}/{}/{}{api_path}", percent_encode(&self.repo.org), percent_encode(&self.repo.repo_name));
        let mut config = format!("url = {}\nrequest = {}\nheader = \"Accept: application/json\"\n", curl_quote(&url), curl_quote(method));
        if let Some(a) = auth { config.push_str(&a.config_lines()); }
        if let Some(b) = body { config.push_str(&format!("header = \"Content-Type: application/json\"\ndata-raw = {}\n", curl_quote(&serde_json::to_string(b)?))); }
        let args = argv!["--silent", "--show-error", "--proto", "=https", "--max-redirs", "0", "--max-time", self.timeout.as_secs().clamp(1, 300), "--config", "-", "--write-out", "\n%{http_code}"];
        let ran = run_captured(&curl, &args, &self.project, Some(config.as_bytes()), self.timeout + Duration::from_secs(5))?;
        let secret = auth.map(BitbucketAuth::secret);
        if ran.timed_out { return Err(pr_error(ErrorKind::Timeout, "Bitbucket did not answer in time.")); }
        if !ran.ok { return Err(pr_error(ErrorKind::Unknown, format!("curl could not reach Bitbucket: {}", redact(ran.stderr.trim(), secret).lines().next().unwrap_or("no reason given")))); }
        let out = ran.stdout.trim_end_matches(['\r', '\n']);
        let (text, code) = out.rsplit_once('\n').unwrap_or(("", out));
        let status: u16 = code.trim().parse().map_err(|_| pr_error(ErrorKind::Unknown, "curl gave no HTTP status for Bitbucket."))?;
        if matches!(status, 401 | 403) { return Err(pr_error(ErrorKind::NotAuthenticated, format!("Bitbucket is not signed in. {}", Host::Bitbucket.auth_hint()))); }
        if (300..400).contains(&status) { return Err(pr_error(ErrorKind::Unknown, format!("Bitbucket answered with a redirect ({status}), which is not followed so the credential stays here."))); }
        if !(200..300).contains(&status) { return Err(pr_error(ErrorKind::Unknown, format!("Bitbucket API error (HTTP {status}): {}", bitbucket_said(text, secret)))); }
        if text.trim().is_empty() { Ok(json!({})) } else { parse_json(text, if api_path.is_empty() { "repository" } else { api_path }, Host::Bitbucket) }
    }

    fn az_args(&self, mut args: Vec<String>, project: bool) -> Vec<String> {
        args.extend(argv![format!("--org=https://dev.azure.com/{}", percent_encode(&self.repo.org)), "--output", "json"]);
        if project { args.push(format!("--project={}", self.repo.project.as_deref().unwrap_or(""))); }
        args
    }
    fn cli_prs(&self, args: &[String], ctx: &str) -> Result<Vec<PrSummary>> {
        let norm = |x: &Value| match self.host() { Host::Github => normalize_github(x), Host::Gitlab => normalize_gitlab(x), Host::Azure => normalize_azure(x, &self.repo), Host::Bitbucket => normalize_bitbucket(x) };
        Ok(self.cli_json(args, ctx, "[]")?.as_array().map_or_else(Vec::new, |a| a.iter().map(norm).filter(|p| p.number > 0).collect()))
    }

    pub fn list(&self, o: &ListOptions) -> Result<Vec<PrSummary>> {
        let (limit, search) = (clamp_limit(o.limit), o.search.trim());
        let state = match o.state.as_str() { "closed" | "merged" | "all" => o.state.as_str(), _ => "open" };
        match self.host() {
            Host::Github => {
                let mut args = argv!["pr", "list", "--state", state, "--limit", limit, "--json", Self::GH_LIST_FIELDS];
                if !search.is_empty() { args.push(format!("--search={search}")); }
                self.cli_prs(&args, "pr list")
            }
            Host::Gitlab => {
                let mut args = argv!["mr", "list", "-F", "json", "--per-page", limit];
                if let Some(f) = match state { "closed" => Some("--closed"), "merged" => Some("--merged"), "all" => Some("--all"), _ => None } { args.push(f.to_owned()); }
                if !search.is_empty() { args.push(format!("--search={search}")); }
                self.cli_prs(&args, "mr list")
            }
            Host::Azure => {
                let status = match state { "closed" => "abandoned", "merged" => "completed", "all" => "all", _ => "active" };
                let args = self.az_args(argv!["repos", "pr", "list", format!("--repository={}", self.repo.repo_name), "--status", status, "--top", if search.is_empty() { limit } else { MAX_LIMIT }], true);
                let mut matched = filter_search(self.cli_prs(&args, "pr list")?, search);
                matched.truncate(limit as usize);
                Ok(matched)
            }
            Host::Bitbucket => {
                let states = match state { "closed" => "&state=DECLINED&state=SUPERSEDED", "merged" => "&state=MERGED", "all" => "&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED", _ => "&state=OPEN" };
                let (target, pagelen) = (limit as usize, if search.is_empty() { limit.min(50) } else { 50 });
                let (mut path, mut prs) = (format!("/pullrequests?pagelen={pagelen}{states}"), Vec::new());
                let expected = format!("{BITBUCKET_API}/{}/{}/", percent_encode(&self.repo.org), percent_encode(&self.repo.repo_name));
                for _ in 0..4 {
                    let v = self.bitbucket("GET", &path, None)?;
                    prs.extend(filter_search(list_at(&v, "values").iter().map(normalize_bitbucket).filter(|p| p.number > 0).collect(), search));
                    if prs.len() >= target { prs.truncate(target); break; }
                    let Some(next) = opt_text(&v, "next").and_then(|n| n.strip_prefix(&expected).map(|r| format!("/{r}"))).filter(|n| *n != path) else { break };
                    path = next;
                }
                Ok(prs)
            }
        }
    }

    pub fn show(&self, number: u64) -> Result<PrDetail> {
        ensure!(number > 0, "Give a pull request number");
        let n = number.to_string();
        match self.host() {
            Host::Github => {
                let raw = self.cli_json(&argv!["pr", "view", &n, "--json", format!("{},body,comments,reviews,files", Self::GH_LIST_FIELDS)], &format!("pr #{n}"), "")?;
                let (summary, checks) = normalize_github_full(&raw);
                Ok(PrDetail {
                    summary, body: text_at(&raw, "body"), checks,
                    comments: tail_slice(list_at(&raw, "comments"), MAX_PR_COMMENTS).iter().map(|c| comment_of(c, "author", "createdAt")).collect(),
                    reviews: list_at(&raw, "reviews").iter().map(|r| Review { author: pick_author(r.get("author")), state: text_at(r, "state"), body: text_at(r, "body").trim().to_owned() }).collect(),
                    files: list_at(&raw, "files").iter().filter_map(|f| opt_text(f, "path").or_else(|| f.as_str().map(str::to_owned))).collect(),
                })
            }
            Host::Gitlab => {
                let raw = self.cli_json(&argv!["mr", "view", &n, "--comments", "-F", "json"], &format!("mr !{n}"), "")?;
                let (summary, checks) = normalize_gitlab_full(&raw);
                let notes = if raw.get("Notes").is_some() { list_at(&raw, "Notes") } else { list_at(&raw, "notes") };
                let user: Vec<&Value> = notes.iter().filter(|x| !bool_at(x, "system") && !text_at(x, "body").trim().is_empty()).collect();
                let comments = tail_slice(&user, MAX_PR_COMMENTS).iter().map(|x| {
                    let mut c = comment_of(x, "author", "created_at");
                    if let Some(pos) = x.get("position") { (c.path, c.line) = (opt_text(pos, "new_path"), num_at(pos, "new_line")); }
                    c
                }).collect();
                let files = list_at(&raw, "changes").iter().filter_map(|c| opt_text(c, "new_path").or_else(|| opt_text(c, "old_path"))).collect();
                Ok(PrDetail { summary, body: text_at(&raw, "description"), comments, reviews: Vec::new(), checks, files })
            }
            Host::Azure => {
                let raw = self.cli_json(&self.az_args(argv!["repos", "pr", "show", format!("--id={n}")], false), &format!("pr #{n}"), "")?;
                let checks: Vec<Check> = self.cli_json(&self.az_args(argv!["repos", "pr", "policy", "list", format!("--id={n}")], false), "pr policy list", "[]").ok()
                    .and_then(|v| v.as_array().cloned()).unwrap_or_default().into_iter().map(|p| {
                        let st = text_at(&p, "status").to_ascii_lowercase();
                        let status = match st.as_str() { "approved" => "SUCCESS", "rejected" | "broken" => "FAILURE", _ => "PENDING" };
                        Check { name: p.pointer("/configuration/type/displayName").and_then(Value::as_str).unwrap_or("Policy").to_owned(), status: status.to_owned(), url: None, detail: Some(st) }
                    }).collect();
                let mut summary = normalize_azure(&raw, &self.repo);
                (summary.checks_state, summary.checks_summary) = summarize_checks(&checks);
                let reviews = list_at(&raw, "reviewers").iter().map(|r| {
                    let v = r.get("vote").and_then(Value::as_i64).unwrap_or(0);
                    Review { author: pick_author(Some(r)), state: (if v >= 5 { "APPROVED" } else if v <= -5 { "CHANGES_REQUESTED" } else { "COMMENTED" }).to_owned(), body: String::new() }
                }).collect();
                Ok(PrDetail { summary, body: text_at(&raw, "description"), comments: Vec::new(), reviews, checks, files: Vec::new() })
            }
            Host::Bitbucket => {
                let raw = self.bitbucket("GET", &format!("/pullrequests/{n}"), None)?;
                let comments = self.bitbucket("GET", &format!("/pullrequests/{n}/comments?pagelen={MAX_PR_COMMENTS}"), None).map(|v| {
                    list_at(&v, "values").iter().filter(|c| !bool_at(c, "deleted")).map(|c| Comment {
                        author: pick_author(c.get("user")), body: c.pointer("/content/raw").and_then(Value::as_str).unwrap_or("").trim().to_owned(),
                        created_at: opt_text(c, "created_on"), path: c.pointer("/inline/path").and_then(Value::as_str).map(str::to_owned), line: c.pointer("/inline/to").and_then(Value::as_u64),
                    }).filter(|c| !c.body.is_empty()).collect()
                }).unwrap_or_default();
                Ok(PrDetail { summary: normalize_bitbucket(&raw), body: text_at(&raw, "description"), comments, reviews: Vec::new(), checks: Vec::new(), files: Vec::new() })
            }
        }
    }

    pub fn find_for_branch(&self, branch: &str) -> Result<Option<PrSummary>> {
        let branch = branch.trim();
        ensure!(!branch.is_empty() && !branch.starts_with('-'), "Name a branch");
        let prs = match self.host() {
            Host::Github => {
                let fields = format!("{},headRepositoryOwner", Self::GH_LIST_FIELDS);
                let found = self.cli_json(&argv!["pr", "list", format!("--head={branch}"), "--state", "all", "--limit", "30", "--json", fields], "pr list", "[]")?;
                found.as_array().into_iter().flatten().filter(|p| from_owner(p, &self.repo.org)).map(normalize_github).collect()
            }
            Host::Gitlab => self.cli_prs(&argv!["mr", "list", format!("--source-branch={branch}"), "--all", "-F", "json", "--per-page", "5"], "mr list")?,
            Host::Azure => self.cli_prs(&self.az_args(argv!["repos", "pr", "list", format!("--repository={}", self.repo.repo_name), format!("--source-branch={branch}"), "--status", "all", "--top", "5"], true), "pr list")?,
            Host::Bitbucket => {
                let q = percent_encode(&format!("source.branch.name=\"{}\"", branch.replace('\\', "\\\\").replace('"', "\\\"")));
                list_at(&self.bitbucket("GET", &format!("/pullrequests?q={q}&pagelen=5&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED"), None)?, "values").iter().map(normalize_bitbucket).collect()
            }
        };
        Ok(pick_branch_pr(prs, branch))
    }

    pub fn push_branch(&self, branch: &str) -> Result<()> {
        ensure!(!branch.is_empty() && !branch.starts_with('-'), "Name a branch");
        let ran = self.git(&["push", "-u", "--", &self.repo.remote, &format!("refs/heads/{branch}:refs/heads/{branch}")])?;
        ensure!(ran.ok, "Git could not push {branch} to {}\n{}", self.repo.remote, ran.stderr.trim());
        Ok(())
    }

    pub fn create(&self, o: &CreateOptions) -> Result<CreatedPr> {
        let (head, title) = (o.head.trim(), o.title.replace(['\r', '\n'], " ").trim().to_owned());
        ensure!(!head.is_empty() && !head.starts_with('-'), "A head branch is required to create a pull request");
        ensure!(!title.is_empty(), "A title is required to create a pull request");
        let base = o.base.as_deref().map(str::trim).filter(|b| !b.is_empty());
        if let Some(b) = base { ensure!(!b.starts_with('-'), "The base branch cannot start with -"); ensure!(b != head, "The head and base branches are the same ({head})"); }
        if self.host() == Host::Bitbucket { self.require_bitbucket_cloud()?; }
        if o.push { self.push_branch(head)?; }
        if let Some(open) = self.find_for_branch(head)?.filter(|p| p.state == "OPEN") {
            return Ok(CreatedPr { host: self.host(), url: open.url, number: Some(open.number), existing: true, pushed: o.push });
        }
        let url_and_num = |out: &str, m: &str| { let u = url_from_output(out, m); let n = parse_pr_number_from_url(&u); (u, n) };
        let (url, number) = match self.host() {
            Host::Github => {
                let mut args = argv!["pr", "create", format!("--head={head}"), format!("--title={title}"), "--body-file", "-"];
                if let Some(b) = base { args.push(format!("--base={b}")); }
                if o.draft { args.push("--draft".to_owned()); }
                url_and_num(&self.cli(&args, Some(o.body.as_bytes()))?, "/pull/")
            }
            Host::Gitlab => {
                let mut args = argv!["mr", "create", format!("--source-branch={head}"), format!("--title={title}"), format!("--description={}", o.body), "--no-editor", "--yes"];
                if let Some(b) = base { args.push(format!("--target-branch={b}")); }
                if o.draft { args.push("--draft".to_owned()); }
                check_cmdline_budget(Host::Gitlab, &o.body, &args)?;
                url_and_num(&self.cli(&args, None)?, "/-/merge_requests/")
            }
            Host::Azure => {
                let mut args = self.az_args(argv!["repos", "pr", "create", format!("--repository={}", self.repo.repo_name), format!("--source-branch={head}"), format!("--title={title}"), format!("--description={}", o.body)], true);
                if let Some(b) = base { args.push(format!("--target-branch={b}")); }
                if o.draft { args.extend(argv!["--draft", "true"]); }
                check_cmdline_budget(Host::Azure, &o.body, &args)?;
                let n = num_at(&self.cli_json(&args, "pr create", "")?, "pullRequestId").filter(|&n| n > 0);
                (n.map_or_else(|| self.repo.url.clone(), |n| format!("{}/pullrequest/{n}", self.repo.url)), n)
            }
            Host::Bitbucket => {
                let mut payload = json!({ "title": title, "description": &o.body, "source": { "branch": { "name": head } }, "draft": o.draft });
                if let Some(b) = base { payload["destination"] = json!({ "branch": { "name": b } }); }
                let raw = self.bitbucket("POST", "/pullrequests", Some(&payload))?;
                (raw.pointer("/links/html/href").and_then(Value::as_str).unwrap_or("").to_owned(), num_at(&raw, "id").filter(|&n| n > 0))
            }
        };
        ensure!(!url.is_empty(), "{} did not say where the new {} is", self.host().cli_label(), self.host().short_term());
        Ok(CreatedPr { host: self.host(), url, number, existing: false, pushed: o.push })
    }

    pub fn preview(&self, head: Option<&str>, base: Option<&str>) -> Result<Preview> {
        let head = head.map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned).unwrap_or_else(|| self.git_text(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default());
        ensure!(!head.is_empty() && head != "HEAD", "No branch is checked out (HEAD is detached). Give --head BRANCH");
        ensure!(!head.starts_with('-'), "A branch cannot start with -");
        let base = base.map(str::trim).filter(|b| !b.is_empty()).unwrap_or(&self.repo.default_branch).to_owned();
        ensure!(!base.starts_with('-'), "A branch cannot start with -");
        let (remote, mut warnings, mut choices) = (&self.repo.remote, Vec::new(), vec![base.clone()]);
        if base != self.repo.default_branch { choices.push(self.repo.default_branch.clone()); }
        if let Some(refs) = self.git_text(&["for-each-ref", "--format=%(refname:short)", &format!("refs/remotes/{remote}")]) {
            let pfx = format!("{remote}/");
            for name in refs.lines().map(str::trim).filter_map(|r| r.strip_prefix(&pfx))
                .filter(|&n| !n.is_empty() && n != "HEAD" && n != head && !n.starts_with(TASK_BRANCH_PREFIX)) {
                if !choices.iter().any(|c| c == name) { choices.push(name.to_owned()); if choices.len() >= 25 { break; } }
            }
        }
        let log = [format!("{remote}/{base}"), base.clone()].into_iter()
            .find_map(|from| self.git_text(&["log", "--no-merges", "--format=%h%x09%s", "-n", "25", &format!("{from}..{head}"), "--"]));
        let commits: Vec<Commit> = log.as_deref().map_or_else(Vec::new, |text| text.lines().filter(|l| !l.trim().is_empty())
            .map(|l| { let (s, sub) = l.split_once('\t').unwrap_or((l, "")); Commit { sha: s.trim().to_owned(), subject: sub.trim().to_owned() } }).collect());
        if log.is_none() { warnings.push(format!("Could not list the commits between {base} and {head}.")); }
        else if commits.is_empty() { warnings.push(format!("{head} has no commits ahead of {base}.")); }
        let pushed = self.git(&["show-ref", "--verify", "--quiet", &format!("refs/remotes/{remote}/{head}")]).is_ok_and(|r| r.ok);
        let unpushed = if pushed { self.git_text(&["rev-list", "--count", &format!("{remote}/{head}..{head}")]).and_then(|n| n.parse().ok()).unwrap_or(0) } else { commits.len() };
        if !pushed { warnings.push(format!("{head} is not on {remote} yet; Create PR pushes it when Push is ticked.")); }
        else if unpushed > 0 { warnings.push(format!("{head} has {unpushed} commit{} not on {remote} yet.", if unpushed == 1 { "" } else { "s" })); }
        let existing_pr = self.find_for_branch(&head).unwrap_or_else(|e| { warnings.push(format!("Could not look for an open {}: {e}", self.host().short_term())); None });
        let proposed_title = commits.first().map(|c| c.subject.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| head.clone());
        let proposed_body = if commits.is_empty() { String::new() } else {
            format!("## Commits\n\n{}", commits.iter().map(|c| format!("- `{}` {}", c.sha, if c.subject.is_empty() { "(no subject)" } else { c.subject.as_str() })).collect::<Vec<_>>().join("\n"))
        };
        Ok(Preview { repo: self.repo.clone(), commit_count: commits.len(), head, base, base_choices: choices, commits, pushed, unpushed_count: unpushed, warnings, existing_pr, proposed_title, proposed_body })
    }

    fn require_github(&self) -> Result<()> {
        if self.host() != Host::Github { return Err(pr_error(ErrorKind::NotSupportedRepo, format!("Issue context reads GitHub issues; this repository is on {}.", self.host().label()))); }
        Ok(())
    }
    pub fn issues(&self, o: &ListOptions) -> Result<Vec<IssueSummary>> {
        self.require_github()?;
        let state = match o.state.as_str() { "closed" | "all" => o.state.as_str(), _ => "open" };
        let mut args = argv!["issue", "list", "--state", state, "--limit", clamp_limit(o.limit), "--json", "number,title,url,state,labels,updatedAt"];
        if !o.search.trim().is_empty() { args.push(format!("--search={}", o.search.trim())); }
        Ok(self.cli_json(&args, "issue list", "[]")?.as_array().map_or_else(Vec::new, |a| a.iter().map(issue_summary).filter(|i| i.number > 0).collect()))
    }
    pub fn issue(&self, number: u64) -> Result<IssueDetail> {
        self.require_github()?;
        ensure!(number > 0, "Give an issue number");
        let raw = self.cli_json(&argv!["issue", "view", number, "--json", "number,title,body,url,state,labels,comments"], &format!("issue #{number}"), "")?;
        let summary = issue_summary(&raw);
        ensure!(summary.number > 0, "GitHub issue #{number} could not be read");
        let all = list_at(&raw, "comments");
        Ok(IssueDetail { summary, body: text_at(&raw, "body"), comments: tail_slice(all, MAX_ISSUE_COMMENTS).iter().map(|c| comment_of(c, "author", "createdAt")).collect(), total_comments: all.len() })
    }
}
// --- Prompt context ---

fn chars(s: &str) -> usize { s.chars().count() }
fn one_line(s: &str) -> String { s.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ") }
fn opt_fmt(prefix: &str, v: &str, suffix: &str) -> String { if v.is_empty() { String::new() } else { format!("{prefix}{v}{suffix}") } }
pub fn truncate_text(text: &str, limit: usize) -> String {
    const MARK: &str = "\u{2026} (truncated)";
    if limit == 0 { return String::new(); }
    if chars(text) <= limit { return text.to_owned(); }
    let mark = chars(MARK);
    if limit <= mark { cap_chars(text, limit) } else { format!("{}{MARK}", cap_chars(text, limit - mark).trim_end()) }
}
fn fit_newest_lines(lines: &[String], available: usize, heading: impl Fn(usize) -> String) -> String {
    if lines.is_empty() || available <= 32 { return String::new(); }
    let (mut kept, mut used) = (Vec::new(), 0usize);
    for i in (0..lines.len()).rev() {
        let (line, line_len, h) = (&lines[i], chars(&lines[i]), chars(&heading(i)));
        if h + used + 1 + line_len <= available { used += 1 + line_len; kept.push(line.clone()); }
        else { if kept.is_empty() { let space = available.saturating_sub(h + 1); if space > 20 { kept.push(truncate_text(line, space)); } } break; }
    }
    if kept.is_empty() { return String::new(); }
    kept.reverse();
    format!("{}\n{}", heading(lines.len() - kept.len()), kept.join("\n"))
}
#[allow(clippy::too_many_arguments)]
fn append_description_and_lines(
    mut out: String, desc_prefix: &str, body: &str, min_remaining: usize, min_body: usize,
    reserve_frac: (usize, usize), reserve_cap: usize, lines: &[String], max_chars: usize, heading: impl Fn(usize) -> String,
) -> String {
    let mut out_len = chars(&out);
    if out_len >= max_chars { return truncate_text(&out, max_chars); }
    let pfx_len = chars(desc_prefix);
    let remaining = max_chars.saturating_sub(out_len + pfx_len);
    if remaining == 0 && min_remaining == 0 { return truncate_text(&out, max_chars); }
    if remaining > min_remaining {
        let reserve = if lines.is_empty() { 0 } else { (remaining * reserve_frac.0 / reserve_frac.1).min(reserve_cap) };
        let trimmed = body.trim();
        let text = if trimmed.is_empty() { "(none)".to_owned() } else { truncate_text(trimmed, remaining.saturating_sub(reserve).max(min_body)) };
        out_len += pfx_len + chars(&text);
        out.push_str(desc_prefix); out.push_str(&text);
    }
    if !lines.is_empty() {
        let tail = fit_newest_lines(lines, max_chars.saturating_sub(out_len), heading);
        out_len += chars(&tail); out.push_str(&tail);
    }
    if out_len > max_chars { truncate_text(&out, max_chars) } else { out }
}
fn fmt_comment(c: &Comment, empty_fallback: Option<&str>) -> String {
    let at = c.created_at.as_deref().map_or_else(String::new, |t| format!(", {}", t.get(..10).unwrap_or(t)));
    let place = c.path.as_deref().map_or_else(String::new, |p| format!(" ({p}{})", c.line.map_or_else(String::new, |l| format!(":{l}"))));
    let b = c.body.replace("\r\n", "\n");
    let body = match (b.trim(), empty_fallback) { ("", Some(f)) => f, (t, _) => t };
    format!("- {}{at}{place}: {}", c.author, truncate_text(body, COMMENT_CAP))
}

pub fn format_issue_context(d: &IssueDetail, max_chars: usize) -> String {
    if max_chars == 0 { return String::new(); }
    let i = &d.summary;
    let mut head = vec![
        format!("GitHub issue context (added by Entomatica from linked issue #{})", i.number),
        format!("Issue: #{}{}{}", i.number, opt_fmt(" ", &one_line(&i.title), ""), opt_fmt(" (", &i.url, ")")),
    ];
    if !i.state.is_empty() { head.push(format!("State: {}", i.state)); }
    if !i.labels.is_empty() { head.push(format!("Labels: {}", i.labels.join(", "))); }
    let older = d.total_comments.saturating_sub(d.comments.len());
    let lines: Vec<String> = d.comments.iter().map(|c| fmt_comment(c, Some("(empty)"))).collect();
    append_description_and_lines(head.join("\n"), "\nDescription:\n", &d.body, 0, 0, (2, 5), 4_000, &lines, max_chars, |omitted| {
        let total = older + omitted;
        format!("\n\nRecent comments, oldest first{}:", if total > 0 { format!(" ({total} older not shown)") } else { String::new() })
    })
}

pub fn format_pr_context(d: &PrDetail, review: bool, max_chars: usize) -> String {
    if max_chars == 0 { return String::new(); }
    let (p, term, prefix) = (&d.summary, d.summary.host.term(), d.summary.host.prefix());
    let intro = if review { format!("Review this {term} read-only. Do not push or change the remote; report findings.") } else { format!("Work on this {term}: address the review feedback and failing checks below.") };
    let mut meta = vec![
        format!("{term}: {prefix}{}{}{}", p.number, opt_fmt(" ", &one_line(&p.title), ""), opt_fmt(" (", &p.url, ")")),
        format!("Host: {} \u{b7} Author: {} \u{b7} Branch: {} \u{2192} {}", p.host.label(), p.author, p.head_ref_name, p.base_ref_name),
        format!("State: {}{}{}", if p.is_draft { "DRAFT" } else { p.state.as_str() }, opt_fmt(" \u{b7} Review: ", &p.review_decision, ""), p.checks_summary.as_deref().map_or_else(String::new, |c| format!(" \u{b7} Checks: {c}"))),
    ];
    if p.mergeable == "CONFLICTING" { meta.push("Mergeable: CONFLICTING (has merge conflicts with the base branch)".to_owned()); }
    let mut parts = vec![intro, String::new(), meta.join("\n")];
    let failing: Vec<&Check> = d.checks.iter().filter(|c| c.status == "FAILURE").collect();
    if !failing.is_empty() {
        parts.extend([String::new(), "Failing checks:".to_owned()]);
        parts.extend(failing.into_iter().map(|c| format!("- {}{}{}", c.name, c.detail.as_deref().map_or_else(String::new, |d| format!(" ({d})")), c.url.as_deref().map_or_else(String::new, |u| format!(" {u}")))));
    }
    if !d.files.is_empty() {
        let shown: Vec<String> = d.files.iter().take(40).map(|f| format!("- {f}")).collect();
        let more = if d.files.len() > 40 { format!("\n (+{} more)", d.files.len() - 40) } else { String::new() };
        parts.extend([String::new(), format!("Changed files ({}):\n{}{more}", d.files.len(), shown.join("\n"))]);
    }
    let mut feedback: Vec<String> = d.reviews.iter().filter(|r| !r.body.is_empty())
        .map(|r| format!("- [Review {}] {}: {}", r.state, r.author, truncate_text(&r.body.replace("\r\n", "\n"), COMMENT_CAP))).collect();
    feedback.extend(d.comments.iter().map(|c| fmt_comment(c, None)));
    append_description_and_lines(parts.join("\n"), "\n\nDescription:\n", &d.body, 40, 80, (1, 2), 5_000, &feedback, max_chars, |omitted| {
        format!("\n\nReview comments{}:", if omitted > 0 { format!(" ({omitted} older not shown)") } else { String::new() })
    })
}

pub fn issue_prompt_context(project: &Path, number: u64) -> Result<String> {
    Ok(format_issue_context(&Client::detect(project, "origin", None, Tools::default())?.issue(number)?, CONTEXT_MAX_CHARS))
}
// --- CLI ---
struct Args { positional: Vec<String>, values: Vec<(String, String)>, switches: Vec<String> }
impl Args {
    fn parse(args: &[OsString], valued: &[&str], switches: &[&str]) -> Result<Args> {
        let (mut out, mut it) = (Args { positional: Vec::new(), values: Vec::new(), switches: Vec::new() }, args.iter());
        while let Some(raw) = it.next() {
            let a = raw.to_str().context("An argument is not valid Unicode")?;
            if a == "--" {
                for rest in it {
                    out.positional.push(rest.to_str().context("An argument is not valid Unicode")?.to_owned());
                }
                break;
            }
            if let Some(rest) = a.strip_prefix("--") {
                let (name, inline) = rest.split_once('=').map_or((rest, None), |(n, v)| (n, Some(v.to_owned())));
                if matches!(name, "remote" | "host") || valued.contains(&name) {
                    let v = match inline { Some(v) => v, None => it.next().and_then(|v| v.to_str()).with_context(|| format!("--{name} needs a value"))?.to_owned() };
                    out.values.push((name.to_owned(), v));
                } else if (name == "json" || switches.contains(&name)) && inline.is_none() { out.switches.push(name.to_owned()); }
                else { bail!("Unknown option --{name}"); }
            } else { out.positional.push(a.to_owned()); }
        }
        Ok(out)
    }
    fn get(&self, name: &str) -> Option<String> { self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone()) }
    fn has(&self, name: &str) -> bool { self.switches.iter().any(|s| s == name) }
    fn number(&self, usage: &str) -> Result<u64> {
        let n = self.positional.first().with_context(|| format!("Usage: {usage}"))?;
        n.trim_start_matches(['#', '!']).parse().ok().filter(|&n| n > 0).with_context(|| format!("{n} is not a number. Usage: {usage}"))
    }
    fn list_opts(&self) -> Result<ListOptions> {
        let limit = self.get("limit").map_or(Ok(DEFAULT_LIMIT), |l| l.parse().ok().filter(|&n| n > 0).with_context(|| format!("--limit {l} is not a whole number")))?;
        Ok(ListOptions { state: self.get("state").unwrap_or_default(), limit, search: self.get("search").unwrap_or_default() })
    }
    fn max_chars(&self) -> Result<usize> {
        self.get("max-chars").map_or(Ok(CONTEXT_MAX_CHARS), |m| m.parse().ok().filter(|&n| n > 0).with_context(|| format!("--max-chars {m} is not a positive whole number")))
    }
    fn client(&self, project: &Path) -> Result<Client> {
        let host = match self.get("host") { Some(h) if h != "auto" => Some(Host::parse(&h).with_context(|| format!("--host {h}: use github, gitlab, azure or bitbucket"))?), _ => None };
        Client::detect(project, &self.get("remote").unwrap_or_else(|| "origin".to_owned()), host, Tools::default())
    }
}
fn emit<T: Serialize>(as_json: bool, val: &T, text: impl FnOnce() -> String) -> Result<()> {
    if as_json { println!("{}", serde_json::to_string_pretty(val)?); } else { let s = text(); if !s.is_empty() { println!("{s}"); } }
    Ok(())
}
fn summary_line(p: &PrSummary) -> String {
    let state = if p.state == "OPEN" && p.is_draft { "Draft".to_owned() } else {
        let mut ch = p.state.chars();
        ch.next().map_or_else(String::new, |c| format!("{c}{}", ch.as_str().to_lowercase()))
    };
    let mut extra = Vec::new();
    match p.review_decision.as_str() { "APPROVED" => extra.push("approved"), "CHANGES_REQUESTED" => extra.push("changes requested"), "REVIEW_REQUIRED" => extra.push("review needed"), _ => {} }
    match p.checks_state.as_str() { "SUCCESS" => extra.push("checks passed"), "FAILURE" => extra.push("checks failing"), "PENDING" => extra.push("checks running"), _ => {} }
    if p.mergeable == "CONFLICTING" { extra.push("conflicts"); }
    format!("{}{:<5} {:<6} {}  ({} \u{2192} {}){}  {}", p.host.prefix(), p.number, state, one_line(&p.title), p.head_ref_name, p.base_ref_name,
        if extra.is_empty() { String::new() } else { format!(" [{}]", extra.join(", ")) }, p.url)
}
fn head_of(a: &Args, client: &Client) -> Result<String> {
    if let Some(h) = a.get("head") { return Ok(h); }
    if let Some(t) = a.get("task") { return Ok(format!("{TASK_BRANCH_PREFIX}{}", t.trim_start_matches('#').parse::<u32>().with_context(|| format!("--task {t} is not a task number"))?)); }
    client.git_text(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|h| !h.is_empty() && h != "HEAD").context("No branch is checked out (HEAD is detached). Give --head BRANCH or --task ID")
}

const PR_USAGE: &str = "entomatica pr list|show|create|status|preview [--remote NAME] [--host github|gitlab|azure|bitbucket] [--json]";
const ISSUES_USAGE: &str = "entomatica issues [list] [--state open|closed|all] [--limit N] [--search Q] [--json] | issues show N [--json] [--context]";

pub fn run_pr(project: &Path, args: &[OsString]) -> Result<u8> {
    let (sub, rest) = (args.first().and_then(|s| s.to_str()).unwrap_or("list"), if args.is_empty() { args } else { &args[1..] });
    match sub {
        "list" => {
            let a = Args::parse(rest, &["state", "limit", "search"], &[])?;
            let client = a.client(project)?;
            let prs = client.list(&a.list_opts()?)?;
            emit(a.has("json"), &json!({ "repo": &client.repo, "prs": &prs }), || if prs.is_empty() {
                format!("No {}s match on {} {}.", client.repo.host.short_term(), client.repo.host.label(), client.repo.name_with_owner)
            } else { prs.iter().map(summary_line).collect::<Vec<_>>().join("\n") })?;
        }
        "show" => {
            let a = Args::parse(rest, &["max-chars"], &["context", "review"])?;
            let (n, max, client) = (a.number("entomatica pr show N [--json] [--context [--review]]")?, a.max_chars()?, a.client(project)?);
            let d = client.show(n)?;
            if let Some(block) = a.has("context").then(|| format_pr_context(&d, a.has("review"), max)) {
                emit(a.has("json"), &json!({ "repo": &client.repo, "number": n, "context": &block }), || block)?;
            } else {
                emit(a.has("json"), &json!({ "repo": &client.repo, "pr": &d }), || format!("{}\n\n{}", summary_line(&d.summary), d.body.trim()))?;
            }
        }
        "status" => {
            let a = Args::parse(rest, &["head", "task"], &[])?;
            let client = a.client(project)?;
            let head = head_of(&a, &client)?;
            let pr = client.find_for_branch(&head)?;
            emit(a.has("json"), &json!({ "repo": &client.repo, "head": &head, "pr": &pr }), || pr.as_ref().map_or_else(|| format!("No {} for {head} on {}.", client.repo.host.short_term(), client.repo.host.label()), summary_line))?;
        }
        "preview" => {
            let a = Args::parse(rest, &["head", "task", "base"], &[])?;
            let client = a.client(project)?;
            let head = (a.get("head").is_some() || a.get("task").is_some()).then(|| head_of(&a, &client)).transpose()?;
            let p = client.preview(head.as_deref(), a.get("base").as_deref())?;
            emit(a.has("json"), &p, || {
                let mut lines = vec![format!("{} \u{b7} {} \u{b7} {} \u{2192} {} ({} commit{})", p.repo.host.label(), p.repo.name_with_owner, p.head, p.base, p.commit_count, if p.commit_count == 1 { "" } else { "s" })];
                lines.extend(p.commits.iter().map(|c| format!("  {} {}", c.sha, c.subject)));
                lines.extend(p.warnings.iter().map(|w| format!("! {w}")));
                if let Some(e) = &p.existing_pr { lines.push(format!("Already open: {}", summary_line(e))); }
                lines.join("\n")
            })?;
        }
        "create" => {
            let a = Args::parse(rest, &["head", "task", "base", "title", "body", "body-file"], &["draft", "push"])?;
            let client = a.client(project)?;
            let (head, title) = (head_of(&a, &client)?, a.get("title").context("Give --title T")?);
            let body = match (a.get("body"), a.get("body-file")) {
                (Some(_), Some(_)) => bail!("Give --body or --body-file, not both"),
                (Some(b), None) => b,
                (None, Some(f)) if f == "-" => {
                    let mut buf = Vec::new();
                    std::io::stdin().take((MAX_BODY_FILE_BYTES + 1) as u64).read_to_end(&mut buf)?;
                    ensure!(buf.len() <= MAX_BODY_FILE_BYTES, "PR body from stdin exceeds {} KiB limit", MAX_BODY_FILE_BYTES >> 10);
                    String::from_utf8(buf).context("PR body from stdin is not valid UTF-8")?
                }
                (None, Some(f)) => {
                    let p = Path::new(&f);
                    let meta = std::fs::symlink_metadata(p).with_context(|| format!("Could not read {f}"))?;
                    ensure!(!upath::is_symlink_or_reparse(p) && meta.is_file(), "{f} must be a regular file (not a symlink)");
                    ensure!(meta.len() <= MAX_BODY_FILE_BYTES as u64, "{f} exceeds {} KiB limit", MAX_BODY_FILE_BYTES >> 10);
                    let buf = fsx::read_capped(p, MAX_BODY_FILE_BYTES + 1).with_context(|| format!("Could not read {f}"))?;
                    ensure!(buf.len() <= MAX_BODY_FILE_BYTES, "{f} exceeds {} KiB limit", MAX_BODY_FILE_BYTES >> 10);
                    String::from_utf8(buf).with_context(|| format!("{f} is not valid UTF-8"))?
                }
                (None, None) => String::new(),
            };
            let made = client.create(&CreateOptions { head, base: a.get("base"), title, body, draft: a.has("draft"), push: a.has("push") })?;
            emit(a.has("json"), &made, || if made.existing {
                format!("{} {} already open: {}", made.host.short_term(), made.number.map_or_else(String::new, |n| format!("{}{n}", made.host.prefix())), made.url)
            } else { format!("Opened {} {}", made.host.short_term(), made.url) })?;
        }
        "help" | "--help" | "-h" => println!("{PR_USAGE}"),
        other => bail!("Unknown pr subcommand {other}. Usage: {PR_USAGE}"),
    }
    Ok(0)
}

pub fn run_issues(project: &Path, args: &[OsString]) -> Result<u8> {
    let first = args.first().and_then(|s| s.to_str()).unwrap_or("");
    let (sub, rest) = match first { "list" | "show" | "help" | "--help" | "-h" => (first, &args[1..]), _ => ("list", args) };
    match sub {
        "list" => {
            let a = Args::parse(rest, &["state", "limit", "search"], &[])?;
            let client = a.client(project)?;
            let issues = client.issues(&a.list_opts()?)?;
            emit(a.has("json"), &json!({ "repo": &client.repo, "issues": &issues }), || if issues.is_empty() {
                format!("No issues match on {}.", client.repo.name_with_owner)
            } else {
                issues.iter().map(|i| format!("#{:<5} {:<6} {}{}  {}", i.number, i.state.to_lowercase(), one_line(&i.title),
                    if i.labels.is_empty() { String::new() } else { format!(" [{}]", i.labels.join(", ")) }, i.url)).collect::<Vec<_>>().join("\n")
            })?;
        }
        "show" => {
            let a = Args::parse(rest, &["max-chars"], &["context"])?;
            let (n, max, client) = (a.number("entomatica issues show N [--json] [--context]")?, a.max_chars()?, a.client(project)?);
            let d = client.issue(n)?;
            if let Some(block) = a.has("context").then(|| format_issue_context(&d, max)) {
                emit(a.has("json"), &json!({ "number": n, "context": &block }), || block)?;
            } else {
                emit(a.has("json"), &d, || format!("#{} {}\n{}\n\n{}", d.summary.number, one_line(&d.summary.title), d.summary.url, d.body.trim()))?;
            }
        }
        _ => println!("{ISSUES_USAGE}"),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strangers_pull_request_from_a_branch_of_the_same_name_is_not_this_tasks() {
        let from = |login: Value| json!({ "number": 7, "headRefName": "entomatica/3", "headRepositoryOwner": login });
        assert!(from_owner(&from(json!({ "login": "Mine" })), "mine") && from_owner(&json!({ "number": 7 }), "mine"));
        assert!(!from_owner(&from(json!({ "login": "stranger" })), "mine"));
    }

    #[test]
    fn a_secret_at_the_end_of_a_long_error_is_not_shown_in_part() {
        let said = bitbucket_said(&format!("{}app-password-1234567890", "x".repeat(190)), Some("app-password-1234567890"));
        assert!(!said.contains("app-pass"), "{said}");
    }
}
