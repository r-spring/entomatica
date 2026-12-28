//! Finish to an encrypted vault for a repository with no remote (F125).
//!
//! Adapted in behaviour from the FR2 / GAP-02 vault destination logic in `src/finish.ts`
//! (`r-spring/entomatical`, branch `development/entomatica` at revision `1a7e7f0`,
//! GNU GPL version 3 per `LICENSE`).
//!
//! Changes in Rust: reads per-repo config from board preferences (`vault.*`), strictly enforces
//! board `trust` before executing any helper, runs the helper directly (no shell) with visible
//! inherited stdio when interactive or captured windowless stdio (`CREATE_NO_WINDOW`), and scrubs
//! `ELECTRON_*` / `VSCODE_*` from the helper environment.

use crate::program;
use crate::util::path::{is_symlink_or_reparse, is_unc_path, norm_key, normalize_lexical, path_inside, strip_verbatim};
use crate::util::proc::run_with_timeout;
use crate::util::redact::redact_text;
use crate::util::text::quote_arg;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub use crate::util::hash::sha256_hex;

pub const PREF_COMMAND: &str = "vault.command";
pub const PREF_TARGET: &str = "vault.target";
pub const PREF_NAME: &str = "vault.name";
pub const PREF_ARGS: &str = "vault.args";
pub const PREF_VERIFY_ARGS: &str = "vault.verify_args";
pub const PREF_TIMEOUT_SECONDS: &str = "vault.timeout_seconds";

pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const MAX_TIMEOUT_SECS: u64 = 3_600;

const UNTRUSTED_ERR: &str = "Refusing to run the configured vault command: this board is not marked as trusted on this computer. \
     Inspect vault.command and vault.target first, then run  entomatica trust";

pub trait VaultBoard {
    fn project(&self) -> &Path;
    fn pref(&self, key: &str) -> Result<Option<String>>;
    fn is_trusted(&self) -> Result<bool>;
}

pub fn verify_trust_file(entomatica_home: &Path, project: &Path, board_id: Option<&str>) -> Result<bool> {
    let Some(id) = board_id else { return Ok(false) };
    ensure!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()), "This board's identity is damaged");
    let file = entomatica_home.join("boards").join(id);
    if is_symlink_or_reparse(&file) { return Ok(false); }
    let expected = norm_key(project);
    Ok(fs::read_to_string(file).is_ok_and(|saved| norm_key(Path::new(&saved)) == expected))
}

pub fn require_trusted(board: &dyn VaultBoard) -> Result<()> {
    if board.is_trusted()? { Ok(()) } else { bail!("{UNTRUSTED_ERR}") }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultDestination {
    pub id: String, pub name: String, pub target: String, pub command: PathBuf, pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub verify_args: Option<Vec<String>>,
    pub timeout_secs: u64, pub display: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultPlan { pub destination: VaultDestination, pub trusted: bool, pub helper_problem: Option<String>, pub summary: String }

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VaultState { Pending, Uploading, Uploaded }

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VaultOutcome { Uploaded, Verified, Refused, Timeout, Cancelled, MissingHelper, Untrusted }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultDestinationRef { pub id: String, pub name: String, pub target: String, pub display: String }

impl From<&VaultDestination> for VaultDestinationRef {
    fn from(d: &VaultDestination) -> Self { Self { id: d.id.clone(), name: d.name.clone(), target: d.target.clone(), display: d.display.clone() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultAttempt { pub at: String, pub outcome: VaultOutcome, #[serde(default, skip_serializing_if = "Option::is_none")] pub exit_code: Option<i32>, pub duration_ms: u64 }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultCheck { pub at: String, pub exit_code: Option<i32>, pub duration_ms: u64, #[serde(default)] pub timed_out: bool }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultRecord {
    pub destination: VaultDestinationRef, pub branch: String, pub sha: String, pub merged_at: String,
    pub state: VaultState, #[serde(default)] pub uncertain: bool, pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last: Option<VaultAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub checked: Option<VaultCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub uploaded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub covered_by: Option<String>,
}

impl VaultRecord {
    pub fn pending(dest: &VaultDestination, branch: impl Into<String>, sha: impl Into<String>, merged_at: impl Into<String>) -> Self {
        Self {
            destination: VaultDestinationRef::from(dest), branch: branch.into(), sha: sha.into(), merged_at: merged_at.into(),
            state: VaultState::Pending, uncertain: false, attempts: 0, last: None, checked: None,
            why: Some("not uploaded yet".to_owned()), uploaded_at: None, covered_by: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultRunKind { Upload, Verify }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode { Visible, Captured }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRun { pub exit_code: Option<i32>, pub timed_out: bool, pub duration_ms: u64 }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultQuestion {
    DestinationChanged { recorded: VaultDestinationRef, current: VaultDestination },
    BranchMoved { branch: String, merged_sha: String, current_tip: String, contains_merged: bool, vault_name: String },
    UncertainLastRun { branch: String, merged_sha: String, vault_name: String, why: Option<String>, has_verify: bool },
}

pub fn blocks_remote_push(board: &dyn VaultBoard) -> Result<bool> {
    Ok(board.pref(PREF_COMMAND)?.is_some_and(|c| !c.trim().is_empty()))
}

/// Validates that `cmd_path` does not reside inside `project` (lexically, via symlinks, or via ancestor).
fn resolve_outside_repo(project: &Path, cmd_path: &Path, must_exist: bool) -> Result<PathBuf> {
    let (repo_abs, cmd_abs) = (normalize_lexical(project), normalize_lexical(cmd_path));
    ensure!(!path_inside(&cmd_abs, &repo_abs), "vault.command is inside the repository, where an agent session can write; install the helper outside the repo");
    let repo_real = fs::canonicalize(project).unwrap_or(repo_abs);
    let cmd_real = match fs::canonicalize(cmd_path) {
        Ok(real) => strip_verbatim(&real),
        Err(err) if !must_exist && err.kind() == ErrorKind::NotFound
            && matches!(fs::symlink_metadata(cmd_path), Err(e) if e.kind() == ErrorKind::NotFound) =>
        {
            let mut anc = cmd_abs.as_path();
            while let Some(parent) = anc.parent() {
                if let Ok(pr) = fs::canonicalize(parent) {
                    ensure!(!path_inside(&pr, &repo_real), "vault.command resolves inside the repository, where an agent session can write; install the helper outside the repo");
                    break;
                }
                anc = parent;
            }
            cmd_abs
        }
        Err(err) => bail!("vault.command cannot be resolved ({err})"),
    };
    ensure!(!path_inside(&cmd_real, &repo_real), "vault.command resolves inside the repository, where an agent session can write; install the helper outside the repo");
    Ok(cmd_real)
}

fn has_ctrl(s: &str) -> bool { s.bytes().any(|b| b < 0x20 || b == 0x7f) }

pub fn load_config(board: &dyn VaultBoard) -> Result<Option<VaultDestination>> {
    let Some(cmd_str) = board.pref(PREF_COMMAND)?.filter(|s| !s.trim().is_empty()) else { return Ok(None) };
    let bad = |why: &str| anyhow::anyhow!("The vault configured in board preferences ({PREF_COMMAND}/{PREF_TARGET}) cannot be used: {why}.");
    if has_ctrl(&cmd_str) { return Err(bad("vault.command contains control characters")); }
    let cmd_path = PathBuf::from(cmd_str.trim());
    if !cmd_path.is_absolute() || is_unc_path(&cmd_path) { return Err(bad("vault.command must be the full local absolute path of an installed helper")); }
    let cmd_real = resolve_outside_repo(board.project(), &cmd_path, false).map_err(|e| bad(&e.to_string()))?;
    let target = board.pref(PREF_TARGET)?.map(|s| s.trim().to_owned()).unwrap_or_default();
    if has_ctrl(&target) { return Err(bad("vault.target contains control characters")); }
    let parse_args = |key: &str, non_empty: bool| -> Result<Option<Vec<String>>> {
        let Some(raw) = board.pref(key)?.filter(|s| !s.trim().is_empty()) else { return Ok(None) };
        let list: Vec<String> = serde_json::from_str(&raw).map_err(|_| bad(&format!("{key} must be a JSON array of strings")))?;
        if (non_empty && list.is_empty()) || list.iter().any(|a| has_ctrl(a)) {
            return Err(bad(&format!("{key} must be a {}JSON array of strings without control characters", if non_empty { "non-empty " } else { "" })));
        }
        Ok(Some(list))
    };
    let args = match parse_args(PREF_ARGS, false)? {
        Some(list) => list,
        None if !target.is_empty() => vec![target.clone()],
        None => return Err(bad("set vault.target (or vault.args) alongside vault.command")),
    };
    let verify_args = parse_args(PREF_VERIFY_ARGS, true)?;
    let timeout_secs = match board.pref(PREF_TIMEOUT_SECONDS)?.filter(|s| !s.trim().is_empty()) {
        Some(raw) => {
            let secs: u64 = raw.trim().parse().map_err(|_| bad("vault.timeout_seconds must be an integer from 1 to 3600"))?;
            if !(1..=MAX_TIMEOUT_SECS).contains(&secs) { return Err(bad("vault.timeout_seconds must be between 1 and 3600")); }
            secs
        }
        None => DEFAULT_TIMEOUT_SECS,
    };
    let cleaned_name = sanitize_label(&board.pref(PREF_NAME)?.unwrap_or_default());
    let name = if !cleaned_name.is_empty() { cleaned_name }
        else if !target.is_empty() { sanitize_label(&target) }
        else { cmd_real.file_name().and_then(|n| n.to_str()).map(sanitize_label).filter(|s| !s.is_empty()).unwrap_or_else(|| "vault".to_owned()) };
    let id = sha256_hex(&serde_json::to_vec(&serde_json::json!([cmd_real.to_string_lossy(), target, args, verify_args]))?)[..16].to_owned();
    let mut parts = vec![quote_arg(&strip_controls(&cmd_real.to_string_lossy()))];
    parts.extend(redact_display_args(&args).into_iter().map(|a| quote_arg(&strip_controls(&a))));
    Ok(Some(VaultDestination { id, name, target, command: cmd_real, args, verify_args, timeout_secs, display: parts.join(" ") }))
}

pub fn plan(board: &dyn VaultBoard) -> Result<Option<VaultPlan>> {
    let Some(destination) = load_config(board)? else { return Ok(None) };
    let trusted = board.is_trusted()?;
    let helper_problem = helper_missing(&destination);
    let summary = if !trusted {
        format!("Vault {} is configured ({}), but this board is not trusted yet. Run  entomatica trust  before uploading.", destination.name, destination.display)
    } else if let Some(problem) = &helper_problem {
        format!("Vault {} cannot run now: {problem}. Finish can still merge locally.", destination.name)
    } else {
        format!("No git remote will be fetched or pushed: Finish merges locally and uploads to {} by running {}.", destination.name, destination.display)
    };
    Ok(Some(VaultPlan { destination, trusted, helper_problem, summary }))
}

pub fn helper_missing(dest: &VaultDestination) -> Option<String> {
    let path = &dest.command;
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Some(format!("its helper {} is not installed (no such file)", path.display())),
    };
    if !meta.is_file() { return Some(format!("its helper {} is not a file", path.display())); }
    #[cfg(windows)] {
        let ok = path.extension().and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "com" | "cmd" | "bat"));
        if !ok { return Some(format!("its helper {} is not a program Windows can start (.exe, .com, .cmd or .bat)", path.display())); }
    }
    #[cfg(unix)] {
        if !crate::util::path::is_executable_file(path) { return Some(format!("its helper {} is not executable", path.display())); }
        if let Some(why) = interpreter_missing(path) { return Some(format!("its helper {} could not be started ({why})", path.display())); }
    }
    None
}

#[cfg(unix)]
fn interpreter_missing(file: &Path) -> Option<String> {
    use std::io::Read;
    let mut buf = [0u8; 256];
    let n = fs::File::open(file).ok()?.read(&mut buf).ok()?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let first = head.split('\n').next().unwrap_or("");
    let rest = first.strip_prefix("#!")?;
    if first.ends_with('\r') {
        return Some("its first line ends in a Windows line ending, which the system reads as part of the interpreter's name".to_owned());
    }
    let mut parts = rest.trim().split(|c: char| c == ' ' || c == '\t').filter(|s| !s.is_empty());
    let Some(interp) = parts.next() else { return Some("its first line starts with #! and names no interpreter".to_owned()) };
    let check = |p: &Path| match fs::metadata(p) {
        Ok(m) if !m.is_file() => Some("is not a file"),
        Ok(_) if !crate::util::path::is_executable_file(p) => Some("is not executable"),
        Ok(_) => None,
        Err(e) if e.kind() == ErrorKind::NotFound => Some("is not installed"),
        Err(_) => Some("is not executable"),
    };
    if let Some(p) = check(Path::new(interp)) { return Some(format!("its first line names the interpreter {interp}, which {p}")); }
    if Path::new(interp).file_name().and_then(|s| s.to_str()) != Some("env") { return None; }
    let mut next = parts.next()?;
    if next == "-S" {
        next = parts.next()?;
        while next.contains('=') || next.starts_with('-') {
            if next == "--" {
                next = parts.next()?;
                break;
            }
            next = parts.next()?;
        }
    }
    if next.starts_with('-') || next.contains('=') { return None; }
    if next.contains('/') {
        return check(Path::new(next)).map(|p| format!("its first line runs {next} through {interp}, and {next} {p}"));
    }
    let found = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|d| d.is_absolute())
        .any(|d| check(&d.join(next)).is_none());
    (!found).then(|| format!("its first line runs {next} through {interp}, and {next} is not on PATH"))
}

pub fn helper_env() -> Vec<(OsString, OsString)> {
    const BLOCKED: &[&str] = &[
        "LD_PRELOAD", "LD_AUDIT", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH",
        "NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONPATH", "PYTHONUSERBASE", "PERL5OPT", "PERL5LIB",
        "RUBYOPT", "RUBYLIB", "BASH_ENV", "ENV", "ZDOTDIR", "CDPATH", "IFS",
        "GCONV_PATH", "LOCPATH", "HOSTALIASES",
        "GIT_SSH_COMMAND", "GIT_EXEC_PATH", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT",
    ];
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut vars: Vec<(OsString, OsString)> = env::vars_os().filter(|(k, _)| {
        let up = k.to_string_lossy().to_ascii_uppercase();
        !up.starts_with("ELECTRON_")
            && !up.starts_with("VSCODE_")
            && !up.starts_with("ENTOMATICA_")
            && !up.starts_with("LD_")
            && !BLOCKED.contains(&up.as_str())
    }).collect();
    #[cfg(windows)]
    {
        if !vars.iter().any(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case("NoDefaultCurrentDirectoryInExePath")) {
            vars.push((OsString::from("NoDefaultCurrentDirectoryInExePath"), OsString::from("1")));
        }
    }
    vars
}

fn safe_helper_cwd(project: &Path) -> PathBuf {
    let candidates = [crate::home::dir().ok(), crate::home::user().ok(), Some(env::temp_dir())];
    for cand in candidates.into_iter().flatten() {
        if cand.is_dir() && !path_inside(&cand, project) { return cand; }
    }
    env::temp_dir()
}

pub fn run_command(board: &dyn VaultBoard, dest: &VaultDestination, kind: VaultRunKind, mode: RunMode) -> Result<VaultRun> {
    require_trusted(board)?;
    run_command_trusted(board, dest, kind, mode)
}

fn run_command_trusted(board: &dyn VaultBoard, dest: &VaultDestination, kind: VaultRunKind, mode: RunMode) -> Result<VaultRun> {
    let raw_args: &[String] = match kind {
        VaultRunKind::Upload => &dest.args,
        VaultRunKind::Verify => dest.verify_args.as_deref().context("This vault has no verification arguments configured (vault.verify_args).")?,
    };
    if let Some(problem) = helper_missing(dest) { bail!("Vault helper cannot run: {problem}"); }
    let cmd_exec = resolve_outside_repo(board.project(), &dest.command, true)?;

    let (exe, full_args) = program::line(&cmd_exec, raw_args)?;
    let mut cmd = Command::new(&exe);
    // Never spawn external helpers with cwd = board.project() (agent-writable DLL/cmd hijack vector).
    cmd.args(&full_args).current_dir(safe_helper_cwd(board.project())).env_clear().envs(helper_env());
    let timeout = Duration::from_secs(dest.timeout_secs);
    let started = Instant::now();

    if matches!(mode, RunMode::Visible) && program::has_console() {
        cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        let mut child = cmd.spawn().with_context(|| format!("Failed to start vault helper {}", dest.command.display()))?;
        let deadline = started + timeout;
        let (exit_code, timed_out) = loop {
            if let Some(st) = child.try_wait()? { break (st.code(), false); }
            if Instant::now() >= deadline {
                let _ = program::end_patiently(&mut child, Duration::from_secs(2));
                break (None, true);
            }
            thread::sleep(Duration::from_millis(25));
        };
        return Ok(VaultRun { exit_code, timed_out, duration_ms: started.elapsed().as_millis() as u64 });
    }

    let res = run_with_timeout(&mut cmd, None, timeout, 0)
        .with_context(|| format!("Failed to start vault helper {}", dest.command.display()))?;
    Ok(VaultRun { exit_code: res.exit_code, timed_out: res.timed_out, duration_ms: started.elapsed().as_millis() as u64 })
}

pub fn classify_run(run: &VaultRun, dest: &VaultDestination) -> (VaultOutcome, bool, Option<String>) {
    if run.timed_out {
        return (VaultOutcome::Timeout, true, Some(format!(
            "its helper did not finish within {} seconds and was stopped, so whether anything reached {} is not known",
            dest.timeout_secs, dest.name
        )));
    }
    match run.exit_code {
        Some(0) => (VaultOutcome::Uploaded, false, None),
        None => (VaultOutcome::Cancelled, true, Some(format!(
            "the upload was cancelled before its helper reported a result, so whether anything reached {} is not known", dest.name
        ))),
        Some(code) => (VaultOutcome::Refused, false, Some(format!("its helper refused it (exit {code})"))),
    }
}

pub fn execute_upload(board: &dyn VaultBoard, dest: &VaultDestination, record: &mut VaultRecord, mode: RunMode, now_utc: &str) -> Result<VaultOutcome> {
    execute_upload_with(board, dest, record, mode, now_utc, |_| Ok(()))
}

pub fn execute_upload_with<F: FnMut(&mut VaultRecord) -> Result<()>>(
    board: &dyn VaultBoard, dest: &VaultDestination, record: &mut VaultRecord, mode: RunMode, now_utc: &str, mut before_spawn: F,
) -> Result<VaultOutcome> {
    // Check board trust ONCE to prevent TOCTOU divergence between recording Untrusted and refusing.
    let bad_attempt = |record: &mut VaultRecord, outcome: VaultOutcome, why: String| {
        record.state = VaultState::Pending;
        record.why = Some(why);
        record.last = Some(VaultAttempt { at: now_utc.to_owned(), outcome, exit_code: None, duration_ms: 0 });
    };
    if !board.is_trusted()? {
        bad_attempt(record, VaultOutcome::Untrusted, "this board is not marked as trusted".to_owned());
        bail!("{UNTRUSTED_ERR}");
    }
    ensure!(record.destination.id == dest.id, "Vault destination changed since approval (expected {}, found {}). Re-approve before uploading.", record.destination.display, dest.display);
    if let Some(problem) = helper_missing(dest) {
        record.uncertain = false;
        bad_attempt(record, VaultOutcome::MissingHelper, problem);
        return Ok(VaultOutcome::MissingHelper);
    }

    record.state = VaultState::Uploading;
    record.uncertain = true;
    record.attempts = record.attempts.saturating_add(1);
    record.why = Some("upload started and has not reported a result yet".to_owned());
    let run = match before_spawn(record).and_then(|()| run_command_trusted(board, dest, VaultRunKind::Upload, mode)) {
        Ok(run) => run,
        Err(e) => {
            (record.state, record.uncertain, record.why) = (VaultState::Pending, false, Some(format!("{e:#}")));
            return Err(e);
        }
    };
    let (outcome, uncertain, why) = classify_run(&run, dest);
    (record.last, record.uncertain, record.why) = (Some(VaultAttempt { at: now_utc.to_owned(), outcome, exit_code: run.exit_code, duration_ms: run.duration_ms }), uncertain, why);
    if outcome == VaultOutcome::Uploaded { (record.state, record.uploaded_at) = (VaultState::Uploaded, Some(now_utc.to_owned())); }
    else { record.state = VaultState::Pending; }
    Ok(outcome)
}

pub fn execute_verify(board: &dyn VaultBoard, dest: &VaultDestination, record: &mut VaultRecord, mode: RunMode, now_utc: &str) -> Result<bool> {
    require_trusted(board)?;
    ensure!(record.destination.id == dest.id, "Vault destination changed since approval (expected {}, found {}). Re-approve before verifying.", record.destination.display, dest.display);
    if dest.verify_args.is_none() || helper_missing(dest).is_some() { return Ok(false); }
    let run = run_command_trusted(board, dest, VaultRunKind::Verify, mode)?;
    record.checked = Some(VaultCheck { at: now_utc.to_owned(), exit_code: run.exit_code, duration_ms: run.duration_ms, timed_out: run.timed_out });
    if !run.timed_out && run.exit_code == Some(0) {
        (record.state, record.uncertain, record.why, record.uploaded_at) = (VaultState::Uploaded, false, None, Some(now_utc.to_owned()));
        record.last = Some(VaultAttempt { at: now_utc.to_owned(), outcome: VaultOutcome::Verified, exit_code: Some(0), duration_ms: run.duration_ms });
        return Ok(true);
    }
    Ok(false)
}

pub fn check_before_retry(record: &VaultRecord, current_dest: &VaultDestination, current_tip: &str, branch_contains_merged_sha: bool) -> Option<VaultQuestion> {
    if record.destination.id != current_dest.id {
        return Some(VaultQuestion::DestinationChanged { recorded: record.destination.clone(), current: current_dest.clone() });
    }
    if !current_tip.is_empty() && current_tip != record.sha {
        return Some(VaultQuestion::BranchMoved {
            branch: record.branch.clone(), merged_sha: record.sha.clone(), current_tip: current_tip.to_owned(),
            contains_merged: branch_contains_merged_sha, vault_name: current_dest.name.clone(),
        });
    }
    record.uncertain.then(|| VaultQuestion::UncertainLastRun {
        branch: record.branch.clone(), merged_sha: record.sha.clone(), vault_name: current_dest.name.clone(),
        why: record.why.clone(), has_verify: current_dest.verify_args.is_some(),
    })
}

pub fn format_status(record: &VaultRecord) -> String {
    let where_merged = format!("{} ({})", record.branch, short_oid(&record.sha));
    let name = &record.destination.name;
    match record.state {
        VaultState::Uploaded => {
            if let Some(cov) = &record.covered_by {
                format!("Merged into {where_merged}; {name} has it with the upload of {}.", short_oid(cov))
            } else if record.last.as_ref().is_some_and(|l| l.outcome == VaultOutcome::Verified) {
                format!("Merged into {where_merged}; {name} already had it (its helper checked).")
            } else {
                format!("Merged into {where_merged} and uploaded to {name}.")
            }
        }
        VaultState::Uploading => format!("Merged into {where_merged} locally. Uploading to {name} now: enter your PIN and touch the key when prompted."),
        VaultState::Pending => {
            let why = record.why.as_deref().unwrap_or("not uploaded yet");
            let tail = if record.uncertain { format!("Check {name} before uploading again.") } else { format!("{name} is behind until it is uploaded.") };
            format!("Merged into {where_merged} locally; upload to {name} pending: {why}. {tail}")
        }
    }
}

pub fn question_text(q: &VaultQuestion) -> (String, String, String) {
    match q {
        VaultQuestion::DestinationChanged { recorded, current } => (
            "Upload to another destination?".to_owned(),
            format!("This task was merged for {}: {}\nThis repo's vault preference now runs: {}\nNothing is uploaded unless you approve the new destination.",
                recorded.name, recorded.display, current.display),
            "Upload there".to_owned(),
        ),
        VaultQuestion::BranchMoved { branch, merged_sha, current_tip, contains_merged, vault_name } => {
            let rel = if *contains_merged { ", which contains it and more".to_owned() }
                else { format!(", which no longer contains {} (it was reset or rewritten)", short_oid(merged_sha)) };
            (
                format!("Upload {branch} as it is now?"),
                format!("{branch} was at {} when this work was merged, and is at {} now{rel}.\nThe upload to {vault_name} would carry {branch} as it is now. Nothing is uploaded unless you confirm.",
                    short_oid(merged_sha), short_oid(current_tip)),
                format!("Upload {}", short_oid(current_tip)),
            )
        }
        VaultQuestion::UncertainLastRun { branch, merged_sha, vault_name, why, has_verify } => {
            let note = if *has_verify { "Its helper's check could not settle it. " } else { "Its helper has no check configured (vault.verify_args). " };
            (
                format!("Upload to {vault_name} again?"),
                format!("The last upload of {branch} at {} did not report a result ({}).\n{note}Look at {vault_name} yourself if you can; nothing is uploaded unless you confirm.",
                    short_oid(merged_sha), why.as_deref().unwrap_or("it was interrupted")),
                "Upload again".to_owned(),
            )
        }
    }
}

fn short_oid(sha: &str) -> &str { sha.char_indices().nth(7).map_or(sha, |(i, _)| &sha[..i]) }

fn strip_controls(s: &str) -> String {
    s.chars().map(|c| if (c as u32) < 0x20 || (c as u32) == 0x7f { ' ' } else { c }).collect()
}

fn sanitize_label(s: &str) -> String {
    strip_controls(s).trim().chars().take(60).collect()
}

fn is_secret_key(key: &str) -> bool {
    let low = key.trim_start_matches('-').to_ascii_lowercase();
    ["token", "secret", "pass", "key", "auth"].iter().any(|w| low.contains(w))
}

fn redact_value(s: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(s.len()), s);
    while let Some(p) = rest.find("://") {
        out.push_str(&redact_text(&rest[..p + 3]).replace("[redacted]", "[REDACTED]"));
        let after = &rest[p + 3..];
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let auth = &after[..end];
        if let Some(at) = auth.rfind('@') {
            match auth[..at].split_once(':') {
                Some((u, _)) => { out.push_str(u); out.push_str(":[REDACTED]@"); }
                None => out.push_str("[REDACTED]@"),
            }
            out.push_str(&auth[at + 1..]);
        } else {
            out.push_str(auth);
        }
        rest = &after[end..];
    }
    out.push_str(&redact_text(rest).replace("[redacted]", "[REDACTED]"));
    out
}

/// Hides the values in `name=value`, `name:value` and `Bearer value` whose name says they are secret,
/// wherever they are in an argument: in a list, an address's query, or a header.
fn redact_pairs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for part in s.split_inclusive([',', '&', '?', ';', '#']) {
        let (body, end) = part.strip_suffix([',', '&', '?', ';', '#']).map_or((part, ""), |b| (b, &part[b.len()..]));
        match body.find(['=', ':']).filter(|&at| at > 0 && !body[at + 1..].is_empty() && !body[at..].starts_with("://")) {
            Some(at) if is_secret_key(&body[..at]) => { out.push_str(&body[..=at]); out.push_str("[REDACTED]"); }
            Some(at) if body.as_bytes()[at] == b'=' => { out.push_str(&body[..=at]); out.push_str(&redact_pairs(&body[at + 1..])); }
            _ => match body.split_once(char::is_whitespace) {
                Some((how, rest)) if (how.eq_ignore_ascii_case("bearer") || how.eq_ignore_ascii_case("basic")) && !rest.trim().is_empty() => { out.push_str(how); out.push_str(" [REDACTED]"); }
                _ => out.push_str(body),
            },
        }
        out.push_str(end);
    }
    out
}

pub fn redact_display_args(args: &[String]) -> Vec<String> {
    let (mut out, mut next) = (Vec::with_capacity(args.len()), false);
    for arg in args {
        // A flag with a secret's name can take no value, as --no-keyring does: the next one may.
        if std::mem::take(&mut next) && !(arg.starts_with('-') && is_secret_key(arg)) {
            out.push("[REDACTED]".to_owned());
        } else if arg.contains(['=', ':']) || arg.trim().contains(char::is_whitespace) {
            out.push(redact_pairs(&redact_value(arg)));
        } else if (arg.starts_with('-') && is_secret_key(arg)) || arg.eq_ignore_ascii_case("bearer") || arg.eq_ignore_ascii_case("basic") {
            out.push(arg.clone());
            next = true;
        } else {
            out.push(redact_value(arg));
        }
    }
    out
}

fn split_display_tokens(line: &str) -> Vec<String> {
    let (mut tokens, mut cur, mut quote, mut chars) = (Vec::new(), String::new(), None::<char>, line.chars().peekable());
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                cur.push(ch);
                if q == '"' && ch == '\\' {
                    if let Some(next) = chars.next() { cur.push(next); }
                } else if ch == q {
                    quote = None;
                }
            }
            None if ch == '"' || ch == '\'' => { quote = Some(ch); cur.push(ch); }
            None if ch.is_whitespace() => if !cur.is_empty() { tokens.push(std::mem::take(&mut cur)); }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() { tokens.push(cur); }
    tokens
}

pub fn redact_display(line: &str) -> String {
    let tokens = split_display_tokens(line);
    redact_display_args(&tokens).join(" ")
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;

    #[test]
    fn helper_env_scrubs_loader_and_shell_injection_vars() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved: Vec<_> = ["LD_PRELOAD", "LD_CUSTOM", "BASH_ENV", "PYTHONPATH", "ZDOTDIR", "IFS"]
            .into_iter().map(|k| (k, env::var_os(k))).collect();
        for (k, _) in &saved { env::set_var(k, "bad"); }
        let kept = helper_env();
        for (k, v) in saved {
            match v { Some(val) => env::set_var(k, val), None => env::remove_var(k) }
        }
        for bad in ["LD_PRELOAD", "LD_CUSTOM", "BASH_ENV", "PYTHONPATH", "ZDOTDIR", "IFS"] {
            assert!(!kept.iter().any(|(k, _)| k.to_string_lossy() == bad), "{bad} should be scrubbed");
        }
    }

    #[test]
    fn interpreter_missing_handles_env_s_and_ignores_relative_path() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("helper.sh");
        fs::write(&script, "#!/usr/bin/env -S FOO=1 nonexistent-entomatica-bin\n").unwrap();
        let msg = interpreter_missing(&script).unwrap();
        assert!(msg.contains("nonexistent-entomatica-bin"), "{msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_secret_is_left_in_the_line_that_is_shown() {
        for line in [
            "https://alice:hunter2@host/x?ref=main", "https://alice:hu=hunter2@host/", "--env=TOKEN=hunter2", "--opts=user=a,password=hunter2",
            "https://host/?user=a&token=hunter2", "--no-keyring --token hunter2", "--token:hunter2", "/password:hunter2",
        ] {
            let shown = redact_display(line);
            assert!(!shown.contains("hunter2"), "{line} is shown as {shown}");
        }
        for arg in ["X-Api-Key: hunter2", "Authorization: Basic hunter2", "Bearer\nhunter2"] {
            let shown = redact_display_args(&[arg.to_owned()]).join(" ");
            assert!(!shown.contains("hunter2"), "{arg} is shown as {shown}");
        }
        assert_eq!(redact_display("--file C:/keep/it.txt --ref=main https://host/x"), "--file C:/keep/it.txt --ref=main https://host/x");
    }
}
