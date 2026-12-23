//! Finish to an encrypted vault for a repository with no remote (F125).
//!
//! Adapted in behaviour from the FR2 / GAP-02 vault destination logic in
//! `src/finish.ts` in r-spring/entomatical `development/entomatica` at
//! 1a7e7f0 (GNU GPL version 3, by its LICENSE file).
//!
//! What is kept:
//! - Strict destination validation: `vault.command` must be an absolute path to a helper file
//!   located outside the repository (never inside the repo where an agent session can write to
//!   it), with validated arguments, bounded timeout (`1..=3600` seconds), redacted display line,
//!   and a SHA-256 destination digest so approvals bind to the exact configured command and args.
//! - Pre-flight helper validation (`helper_missing`): verifies file existence, regular file type,
//!   Windows executable extensions (`.exe`, `.com`, `.cmd`, `.bat`), and Unix executability plus
//!   `#!` / `#!/usr/bin/env` interpreter availability without running anything.
//! - Persistent `VaultRecord` state machine and outcome classification (`uploaded`, `verified`,
//!   `refused`, `timeout`, `cancelled`, `missing-helper`, `untrusted`) so a failed, cancelled, or
//!   timed-out upload leaves the local merge intact and retries safely without re-merging.
//! - Environment scrubbing (`helper_env`) removing `ELECTRON_*` and `VSCODE_*` variables.
//!
//! What differs in this new Rust implementation:
//! - Reads per-repo vault config from board preferences (`vault.command`, `vault.target`, plus
//!   optional `vault.name`, `vault.args`, `vault.verify_args`, `vault.timeout_seconds`) and
//!   strictly enforces board `trust` (`VaultBoard::is_trusted` / `verify_trust_file`) before
//!   executing any vault upload or verification command.
//! - Runs the configured helper directly (no shell) with visible inherited stdio in interactive
//!   CLI use so the user sees PIN and hardware-key prompts directly, or captured windowless stdio
//!   (`CREATE_NO_WINDOW`) in non-interactive/test execution; never uses `DETACHED_PROCESS`.

use crate::program;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Board preference key for the absolute path to the external vault helper executable.
pub const PREF_COMMAND: &str = "vault.command";
/// Board preference key for the vault target identifier/destination.
pub const PREF_TARGET: &str = "vault.target";
/// Optional board preference key for a human-readable vault label.
pub const PREF_NAME: &str = "vault.name";
/// Optional board preference key for a JSON array of upload arguments passed to `vault.command`.
pub const PREF_ARGS: &str = "vault.args";
/// Optional board preference key for a JSON array of verification arguments (`exit 0` = vault up to date).
pub const PREF_VERIFY_ARGS: &str = "vault.verify_args";
/// Optional board preference key for the helper timeout in seconds (`1..=3600`, default `600`).
pub const PREF_TIMEOUT_SECONDS: &str = "vault.timeout_seconds";

/// Default timeout in seconds when `vault.timeout_seconds` is unset.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// Maximum allowed timeout in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 3_600;

/// Minimal board interface needed by vault planning and execution.
///
/// `crate::board::Board` implements this cleanly via `self.project`, `self.pref(key)`, and
/// `crate::home::trusted(self)`.
pub trait VaultBoard {
    fn project(&self) -> &Path;
    fn pref(&self, key: &str) -> Result<Option<String>>;
    fn is_trusted(&self) -> Result<bool>;
}

/// Checks Entomatica's on-disk board trust marker (`<entomatica_home>/boards/<32-hex-board-id>`),
/// matching `src/home.rs::trusted`.
pub fn verify_trust_file(
    entomatica_home: &Path,
    project: &Path,
    board_id: Option<&str>,
) -> Result<bool> {
    let Some(id) = board_id else {
        return Ok(false);
    };
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "This board's identity is damaged"
    );
    let mark_file = entomatica_home.join("boards").join(id);
    let expected = project.to_string_lossy();
    Ok(fs::read_to_string(mark_file).is_ok_and(|saved| saved == expected.as_ref()))
}

/// Strictly refuses to run any vault command on an untrusted board.
pub fn require_trusted(board: &dyn VaultBoard) -> Result<()> {
    if board.is_trusted()? {
        return Ok(());
    }
    bail!(
        "Refusing to run the configured vault command: this board is not marked as trusted on this computer. \
         Inspect vault.command and vault.target first, then run  entomatica trust"
    )
}

/// Validated per-repo vault helper configuration loaded from board prefs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultDestination {
    /// 16-hex-char SHA-256 digest of `(command, target, args, verify_args)`.
    pub id: String,
    pub name: String,
    pub target: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_args: Option<Vec<String>>,
    pub timeout_secs: u64,
    /// Redacted single-line rendering of the exact command and upload arguments.
    pub display: String,
}

/// Read-only Finish plan summary when a vault is configured for the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultPlan {
    pub destination: VaultDestination,
    pub trusted: bool,
    pub helper_problem: Option<String>,
    pub summary: String,
}

/// Persistent upload state recorded on a finished task (`facts` key `"vault"`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VaultState {
    Pending,
    Uploading,
    Uploaded,
}

/// Outcome classification of a single vault helper run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VaultOutcome {
    Uploaded,
    Verified,
    Refused,
    Timeout,
    Cancelled,
    MissingHelper,
    Untrusted,
}

/// Snapshot of the destination that was approved and recorded on the task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultDestinationRef {
    pub id: String,
    pub name: String,
    pub target: String,
    pub display: String,
}

impl From<&VaultDestination> for VaultDestinationRef {
    fn from(dest: &VaultDestination) -> Self {
        Self {
            id: dest.id.clone(),
            name: dest.name.clone(),
            target: dest.target.clone(),
            display: dest.display.clone(),
        }
    }
}

/// Outcome of the most recent upload attempt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultAttempt {
    pub at: String,
    pub outcome: VaultOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
}

/// Outcome of the most recent verification (`verify_args`) check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultCheck {
    pub at: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    #[serde(default)]
    pub timed_out: bool,
}

/// Durable record of a locally merged task and its encrypted vault upload status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultRecord {
    pub destination: VaultDestinationRef,
    pub branch: String,
    pub sha: String,
    pub merged_at: String,
    pub state: VaultState,
    #[serde(default)]
    pub uncertain: bool,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<VaultAttempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<VaultCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploaded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<String>,
}

impl VaultRecord {
    /// Creates a pending record right after local merge and before the helper starts.
    pub fn pending(
        dest: &VaultDestination,
        branch: impl Into<String>,
        sha: impl Into<String>,
        merged_at: impl Into<String>,
    ) -> Self {
        Self {
            destination: VaultDestinationRef::from(dest),
            branch: branch.into(),
            sha: sha.into(),
            merged_at: merged_at.into(),
            state: VaultState::Pending,
            uncertain: false,
            attempts: 0,
            last: None,
            checked: None,
            why: Some("not uploaded yet".to_owned()),
            uploaded_at: None,
            covered_by: None,
        }
    }
}

/// Which argument list to run on the configured vault helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultRunKind {
    Upload,
    Verify,
}

/// How stdio is attached when invoking the vault helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Interactive visible execution (inherits stdin/stdout/stderr when a console is attached) so
    /// the user directly sees progress and PIN/YubiKey prompts. Never uses `DETACHED_PROCESS`.
    Visible,
    /// Captured non-interactive execution with `CREATE_NO_WINDOW` on Windows (for tests or checks).
    Captured,
}

/// Raw exit details of a single helper invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
}

/// Conditions only the user may confirm before retrying a pending vault upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultQuestion {
    DestinationChanged {
        recorded: VaultDestinationRef,
        current: VaultDestination,
    },
    BranchMoved {
        branch: String,
        merged_sha: String,
        current_tip: String,
        contains_merged: bool,
        vault_name: String,
    },
    UncertainLastRun {
        branch: String,
        merged_sha: String,
        vault_name: String,
        why: Option<String>,
        has_verify: bool,
    },
}

/// Returns `true` when the repository has a vault configured (`vault.command` is set), meaning
/// Finish must merge locally only and skip all git remote fetch/push calls.
pub fn blocks_remote_push(board: &dyn VaultBoard) -> Result<bool> {
    Ok(board
        .pref(PREF_COMMAND)?
        .is_some_and(|cmd| !cmd.trim().is_empty()))
}

/// Loads and validates the per-repo vault configuration from board prefs (`vault.command`,
/// `vault.target`, and optional `vault.args`, `vault.verify_args`, `vault.name`,
/// `vault.timeout_seconds`).
///
/// Returns `Ok(None)` when `vault.command` is unset. Returns an error if the configuration is
/// malformed or unsafe (for example, pointing to a command inside the repository).
pub fn load_config(board: &dyn VaultBoard) -> Result<Option<VaultDestination>> {
    let raw_cmd = board.pref(PREF_COMMAND)?;
    let Some(cmd_str) = raw_cmd.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let bad = |why: &str| {
        anyhow::anyhow!(
            "The vault configured in board preferences ({PREF_COMMAND}/{PREF_TARGET}) cannot be used: {why}."
        )
    };

    if cmd_str.contains('\0')
        || cmd_str
            .chars()
            .any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f)
    {
        return Err(bad("vault.command contains control characters"));
    }
    let cmd_path = PathBuf::from(cmd_str.trim());
    if !cmd_path.is_absolute() {
        return Err(bad(
            "vault.command must be the full absolute path of an installed helper",
        ));
    }

    // Reject any helper inside the repository (both lexically and after symlink resolution).
    let repo_abs = normalize_lexical(board.project());
    let cmd_abs = normalize_lexical(&cmd_path);
    if path_within(&repo_abs, &cmd_abs) {
        return Err(bad(
            "vault.command is inside the repository, where an agent session can write; install the helper outside the repo",
        ));
    }
    let repo_real = fs::canonicalize(board.project()).unwrap_or_else(|_| repo_abs.clone());
    let cmd_real = match fs::canonicalize(&cmd_path) {
        Ok(real) => clean_canonical(real),
        Err(err) => {
            let is_plain_missing = err.kind() == std::io::ErrorKind::NotFound
                && matches!(fs::symlink_metadata(&cmd_path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            if !is_plain_missing {
                return Err(bad(&format!("vault.command cannot be resolved ({err})")));
            }
            // Check nearest existing ancestor so <symlink-to-repo>/missing.exe is still rejected.
            let mut ancestor = cmd_abs.as_path();
            while let Some(parent) = ancestor.parent() {
                if let Ok(parent_real) = fs::canonicalize(parent) {
                    if path_within(&repo_real, &parent_real) {
                        return Err(bad(
                            "vault.command resolves inside the repository, where an agent session can write; install the helper outside the repo",
                        ));
                    }
                    break;
                }
                ancestor = parent;
            }
            cmd_abs.clone()
        }
    };
    if path_within(&repo_real, &cmd_real) {
        return Err(bad(
            "vault.command resolves inside the repository, where an agent session can write; install the helper outside the repo",
        ));
    }

    let target = board
        .pref(PREF_TARGET)?
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    if target.contains('\0') {
        return Err(bad("vault.target contains NUL bytes"));
    }

    let explicit_args = match board.pref(PREF_ARGS)? {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed: Vec<String> = serde_json::from_str(&raw)
                .map_err(|_| bad("vault.args must be a JSON array of strings"))?;
            if parsed.iter().any(|a| a.contains('\0')) {
                return Err(bad("vault.args must not contain NUL bytes"));
            }
            Some(parsed)
        }
        _ => None,
    };

    let args = match explicit_args {
        Some(list) => list,
        None => {
            if target.is_empty() {
                return Err(bad(
                    "set vault.target (or vault.args) alongside vault.command",
                ));
            }
            vec![target.clone()]
        }
    };

    let verify_args = match board.pref(PREF_VERIFY_ARGS)? {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed: Vec<String> = serde_json::from_str(&raw)
                .map_err(|_| bad("vault.verify_args must be a JSON array of strings"))?;
            if parsed.is_empty() || parsed.iter().any(|a| a.contains('\0')) {
                return Err(bad("vault.verify_args must be a non-empty JSON array of strings"));
            }
            Some(parsed)
        }
        _ => None,
    };

    let timeout_secs = match board.pref(PREF_TIMEOUT_SECONDS)? {
        Some(raw) if !raw.trim().is_empty() => {
            let secs: u64 = raw
                .trim()
                .parse()
                .map_err(|_| bad("vault.timeout_seconds must be an integer from 1 to 3600"))?;
            if !(1..=MAX_TIMEOUT_SECS).contains(&secs) {
                return Err(bad("vault.timeout_seconds must be between 1 and 3600"));
            }
            secs
        }
        _ => DEFAULT_TIMEOUT_SECS,
    };

    let raw_name = board.pref(PREF_NAME)?.unwrap_or_default();
    let cleaned_name = sanitize_label(&raw_name);
    let name = if !cleaned_name.is_empty() {
        cleaned_name
    } else if !target.is_empty() {
        sanitize_label(&target)
    } else {
        cmd_real
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_label)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "vault".to_owned())
    };

    // timeout_secs is intentionally excluded so adjusting wait time does not invalidate approvals.
    let digest_input = serde_json::to_vec(&serde_json::json!([
        cmd_real.to_string_lossy(),
        target,
        args,
        verify_args,
    ]))?;
    let id = sha256_hex(&digest_input)[..16].to_owned();

    let redacted_args = redact_display_args(&args);
    let mut display_parts = Vec::with_capacity(1 + redacted_args.len());
    display_parts.push(quote_display_word(&cmd_real.to_string_lossy()));
    for arg in &redacted_args {
        display_parts.push(quote_display_word(arg));
    }
    let display = display_parts.join(" ");

    Ok(Some(VaultDestination {
        id,
        name,
        target,
        command: cmd_real,
        args,
        verify_args,
        timeout_secs,
        display,
    }))
}

/// Builds a read-only Finish plan for a repository with a configured vault. Never runs anything.
pub fn plan(board: &dyn VaultBoard) -> Result<Option<VaultPlan>> {
    let Some(destination) = load_config(board)? else {
        return Ok(None);
    };
    let trusted = board.is_trusted()?;
    let helper_problem = helper_missing(&destination);
    let summary = if !trusted {
        format!(
            "Vault {} is configured ({}), but this board is not trusted yet. Run  entomatica trust  before uploading.",
            destination.name, destination.display
        )
    } else if let Some(problem) = &helper_problem {
        format!(
            "Vault {} cannot run now: {problem}. Finish can still merge locally.",
            destination.name
        )
    } else {
        format!(
            "No git remote will be fetched or pushed: Finish merges locally and uploads to {} by running {}.",
            destination.name, destination.display
        )
    };
    Ok(Some(VaultPlan {
        destination,
        trusted,
        helper_problem,
        summary,
    }))
}

/// Pre-flight check explaining why a vault helper cannot be started, or `None` if it is runnable.
/// Never executes the helper.
pub fn helper_missing(dest: &VaultDestination) -> Option<String> {
    let path = &dest.command;
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            return Some(format!(
                "its helper {} is not installed (no such file)",
                path.display()
            ));
        }
    };
    if !meta.is_file() {
        return Some(format!("its helper {} is not a file", path.display()));
    }
    #[cfg(windows)]
    {
        let valid_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "exe" | "com" | "cmd" | "bat"
                )
            });
        if !valid_ext {
            return Some(format!(
                "its helper {} is not a program Windows can start (.exe, .com, .cmd or .bat)",
                path.display()
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Some(format!(
                "its helper {} is not executable",
                path.display()
            ));
        }
        if let Some(why) = interpreter_missing(path) {
            return Some(format!(
                "its helper {} could not be started ({why})",
                path.display()
            ));
        }
    }
    None
}

#[cfg(unix)]
fn interpreter_missing(file: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;

    let mut f = fs::File::open(file).ok()?;
    let mut buf = [0u8; 256];
    let n = f.read(&mut buf).ok()?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let first_line = head.split('\n').next().unwrap_or("");
    let rest = first_line.strip_prefix("#!")?;
    if first_line.ends_with('\r') {
        return Some(
            "its first line ends in a Windows line ending, which the system reads as part of the interpreter's name"
                .to_owned(),
        );
    }
    let mut parts = rest.trim().split(|c: char| c == ' ' || c == '\t').filter(|s| !s.is_empty());
    let Some(interp) = parts.next() else {
        return Some("its first line starts with #! and names no interpreter".to_owned());
    };
    let check_prog = |p: &Path| -> Option<&'static str> {
        match fs::metadata(p) {
            Ok(m) if !m.is_file() => Some("is not a file"),
            Ok(m) if m.permissions().mode() & 0o111 == 0 => Some("is not executable"),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("is not installed"),
            Err(_) => Some("is not executable"),
        }
    };
    if let Some(problem) = check_prog(Path::new(interp)) {
        return Some(format!(
            "its first line names the interpreter {interp}, which {problem}"
        ));
    }
    if Path::new(interp).file_name().and_then(|s| s.to_str()) != Some("env") {
        return None;
    }
    let mut next_arg = parts.next()?;
    if next_arg == "-S" {
        next_arg = parts.next()?;
    }
    if next_arg.starts_with('-') || next_arg.contains('=') {
        return None;
    }
    if next_arg.contains('/') {
        return check_prog(Path::new(next_arg)).map(|problem| {
            format!("its first line runs {next_arg} through {interp}, and {next_arg} {problem}")
        });
    }
    let path_var = env::var_os("PATH").unwrap_or_default();
    let found = env::split_paths(&path_var).any(|dir| check_prog(&dir.join(next_arg)).is_none());
    if found {
        None
    } else {
        Some(format!(
            "its first line runs {next_arg} through {interp}, and {next_arg} is not on PATH"
        ))
    }
}

/// Scrubbed environment passed to the vault helper (strips `ELECTRON_*` and `VSCODE_*`).
pub fn helper_env() -> Vec<(OsString, OsString)> {
    env::vars_os()
        .filter(|(k, _)| {
            let upper = k.to_string_lossy().to_ascii_uppercase();
            !upper.starts_with("ELECTRON_") && !upper.starts_with("VSCODE_")
        })
        .collect()
}

/// Executes the configured vault helper directly (no shell), strictly enforcing board trust first.
pub fn run_command(
    board: &dyn VaultBoard,
    dest: &VaultDestination,
    kind: VaultRunKind,
    mode: RunMode,
) -> Result<VaultRun> {
    // Hard security gate: NEVER run any vault command on an untrusted board.
    require_trusted(board)?;

    let raw_args: &[String] = match kind {
        VaultRunKind::Upload => &dest.args,
        VaultRunKind::Verify => dest
            .verify_args
            .as_deref()
            .context("This vault has no verification arguments configured (vault.verify_args).")?,
    };

    if let Some(problem) = helper_missing(dest) {
        bail!("Vault helper cannot run: {problem}");
    }

    // Re-canonicalize and re-check against the repo right before spawn to close symlink-swap TOCTOU.
    let repo_abs = normalize_lexical(board.project());
    let cmd_abs = normalize_lexical(&dest.command);
    ensure!(
        !path_within(&repo_abs, &cmd_abs),
        "Vault helper is inside the repository; refusing to run."
    );
    let repo_real = fs::canonicalize(board.project()).unwrap_or(repo_abs);
    let cmd_real = fs::canonicalize(&dest.command).with_context(|| {
        format!(
            "Vault helper {} cannot be resolved before execution",
            dest.command.display()
        )
    })?;
    ensure!(
        !path_within(&repo_real, &cmd_real),
        "Vault helper resolves inside the repository; refusing to run."
    );
    let cmd_exec = clean_canonical(cmd_real);

    let (exe, full_args) = program::line(&cmd_exec, raw_args)?;
    let mut cmd = Command::new(&exe);
    cmd.args(&full_args)
        .current_dir(board.project())
        .env_clear()
        .envs(helper_env());

    match mode {
        RunMode::Visible => {
            // Visible interactive execution: inherit the user's terminal when one is attached.
            // Never use DETACHED_PROCESS. If no console is attached on Windows, avoid popping an
            // unexpected blank console window.
            if program::has_console() {
                cmd.stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
            } else {
                program::windowless(&mut cmd)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
            }
        }
        RunMode::Captured => {
            program::windowless(&mut cmd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
    }

    let started = Instant::now();
    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to start vault helper {}",
            dest.command.display()
        )
    })?;

    // Drain piped output in background threads when captured so a verbose helper never blocks on
    // full stdout/stderr pipe buffers.
    let drain_out = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while matches!(out.read(&mut sink), Ok(n) if n > 0) {}
        })
    });
    let drain_err = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while matches!(err.read(&mut sink), Ok(n) if n > 0) {}
        })
    });

    let deadline = started + Duration::from_secs(dest.timeout_secs);
    let (exit_code, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.code(), false);
        }
        if Instant::now() >= deadline {
            let _ = program::end_patiently(&mut child, Duration::from_secs(2));
            break (None, true);
        }
        thread::sleep(Duration::from_millis(25));
    };

    if let Some(h) = drain_out {
        let _ = h.join();
    }
    if let Some(h) = drain_err {
        let _ = h.join();
    }

    Ok(VaultRun {
        exit_code,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Classifies a completed helper run into its outcome, uncertainty flag, and user-facing reason.
pub fn classify_run(
    run: &VaultRun,
    dest: &VaultDestination,
) -> (VaultOutcome, bool, Option<String>) {
    if run.timed_out {
        return (
            VaultOutcome::Timeout,
            true,
            Some(format!(
                "its helper did not finish within {} seconds and was stopped, so whether anything reached {} is not known",
                dest.timeout_secs, dest.name
            )),
        );
    }
    match run.exit_code {
        Some(0) => (VaultOutcome::Uploaded, false, None),
        None => (
            VaultOutcome::Cancelled,
            true,
            Some(format!(
                "the upload was cancelled before its helper reported a result, so whether anything reached {} is not known",
                dest.name
            )),
        ),
        Some(code) => (
            VaultOutcome::Refused,
            false,
            Some(format!("its helper refused it (exit {code})")),
        ),
    }
}

/// Runs a vault upload for a locally merged `VaultRecord`, strictly enforcing board trust and
/// destination approval binding, and updating `record` with the outcome.
pub fn execute_upload(
    board: &dyn VaultBoard,
    dest: &VaultDestination,
    record: &mut VaultRecord,
    mode: RunMode,
    now_utc: &str,
) -> Result<VaultOutcome> {
    execute_upload_with(board, dest, record, mode, now_utc, |_| Ok(()))
}

/// Runs a vault upload like [`execute_upload`], invoking `before_spawn(&mut record)` after setting
/// `VaultState::Uploading`, `uncertain = true`, and incrementing `attempts` (right before spawning
/// the helper) so callers can persist the in-flight marker durably.
pub fn execute_upload_with<F>(
    board: &dyn VaultBoard,
    dest: &VaultDestination,
    record: &mut VaultRecord,
    mode: RunMode,
    now_utc: &str,
    mut before_spawn: F,
) -> Result<VaultOutcome>
where
    F: FnMut(&mut VaultRecord) -> Result<()>,
{
    if !board.is_trusted()? {
        record.state = VaultState::Pending;
        record.why = Some("this board is not marked as trusted".to_owned());
        record.last = Some(VaultAttempt {
            at: now_utc.to_owned(),
            outcome: VaultOutcome::Untrusted,
            exit_code: None,
            duration_ms: 0,
        });
        require_trusted(board)?;
    }

    ensure!(
        record.destination.id == dest.id,
        "Vault destination changed since approval (expected {}, found {}). Re-approve before uploading.",
        record.destination.display,
        dest.display
    );

    if let Some(problem) = helper_missing(dest) {
        record.state = VaultState::Pending;
        record.uncertain = false;
        record.why = Some(problem);
        record.last = Some(VaultAttempt {
            at: now_utc.to_owned(),
            outcome: VaultOutcome::MissingHelper,
            exit_code: None,
            duration_ms: 0,
        });
        return Ok(VaultOutcome::MissingHelper);
    }

    record.state = VaultState::Uploading;
    record.uncertain = true;
    record.attempts = record.attempts.saturating_add(1);
    record.why = Some("upload started and has not reported a result yet".to_owned());
    before_spawn(record)?;

    let run = run_command(board, dest, VaultRunKind::Upload, mode)?;
    let (outcome, uncertain, why) = classify_run(&run, dest);

    record.last = Some(VaultAttempt {
        at: now_utc.to_owned(),
        outcome,
        exit_code: run.exit_code,
        duration_ms: run.duration_ms,
    });
    record.uncertain = uncertain;
    record.why = why;
    if outcome == VaultOutcome::Uploaded {
        record.state = VaultState::Uploaded;
        record.uploaded_at = Some(now_utc.to_owned());
    } else {
        record.state = VaultState::Pending;
    }
    Ok(outcome)
}

/// Runs `vault.verify_args` (when configured) to settle an uncertain or pending upload record.
/// Returns `Ok(true)` when the helper exits 0 (marking the record `Uploaded` / `Verified`).
pub fn execute_verify(
    board: &dyn VaultBoard,
    dest: &VaultDestination,
    record: &mut VaultRecord,
    mode: RunMode,
    now_utc: &str,
) -> Result<bool> {
    require_trusted(board)?;
    ensure!(
        record.destination.id == dest.id,
        "Vault destination changed since approval (expected {}, found {}). Re-approve before verifying.",
        record.destination.display,
        dest.display
    );
    if dest.verify_args.is_none() {
        return Ok(false);
    }
    if helper_missing(dest).is_some() {
        return Ok(false);
    }
    let run = run_command(board, dest, VaultRunKind::Verify, mode)?;
    record.checked = Some(VaultCheck {
        at: now_utc.to_owned(),
        exit_code: run.exit_code,
        duration_ms: run.duration_ms,
        timed_out: run.timed_out,
    });
    if !run.timed_out && run.exit_code == Some(0) {
        record.state = VaultState::Uploaded;
        record.uncertain = false;
        record.why = None;
        record.uploaded_at = Some(now_utc.to_owned());
        record.last = Some(VaultAttempt {
            at: now_utc.to_owned(),
            outcome: VaultOutcome::Verified,
            exit_code: Some(0),
            duration_ms: run.duration_ms,
        });
        return Ok(true);
    }
    Ok(false)
}

/// Checks whether retrying an upload requires explicit user confirmation first.
pub fn check_before_retry(
    record: &VaultRecord,
    current_dest: &VaultDestination,
    current_tip: &str,
    branch_contains_merged_sha: bool,
) -> Option<VaultQuestion> {
    if record.destination.id != current_dest.id {
        return Some(VaultQuestion::DestinationChanged {
            recorded: record.destination.clone(),
            current: current_dest.clone(),
        });
    }
    if !current_tip.is_empty() && current_tip != record.sha {
        return Some(VaultQuestion::BranchMoved {
            branch: record.branch.clone(),
            merged_sha: record.sha.clone(),
            current_tip: current_tip.to_owned(),
            contains_merged: branch_contains_merged_sha,
            vault_name: current_dest.name.clone(),
        });
    }
    if record.uncertain {
        return Some(VaultQuestion::UncertainLastRun {
            branch: record.branch.clone(),
            merged_sha: record.sha.clone(),
            vault_name: current_dest.name.clone(),
            why: record.why.clone(),
            has_verify: current_dest.verify_args.is_some(),
        });
    }
    None
}

/// Formats one-line user-facing vault status for Finish, `show`, and retries.
pub fn format_status(record: &VaultRecord) -> String {
    let short_sha = short_oid(&record.sha);
    let where_merged = format!("{} ({short_sha})", record.branch);
    let name = &record.destination.name;
    match record.state {
        VaultState::Uploaded => {
            if let Some(covered) = &record.covered_by {
                return format!(
                    "Merged into {where_merged}; {name} has it with the upload of {}.",
                    short_oid(covered)
                );
            }
            if record.last.as_ref().is_some_and(|l| l.outcome == VaultOutcome::Verified) {
                format!("Merged into {where_merged}; {name} already had it (its helper checked).")
            } else {
                format!("Merged into {where_merged} and uploaded to {name}.")
            }
        }
        VaultState::Uploading => format!(
            "Merged into {where_merged} locally. Uploading to {name} now: enter your PIN and touch the key when prompted."
        ),
        VaultState::Pending => {
            let why = record.why.as_deref().unwrap_or("not uploaded yet");
            let tail = if record.uncertain {
                format!("Check {name} before uploading again.")
            } else {
                format!("{name} is behind until it is uploaded.")
            };
            format!("Merged into {where_merged} locally; upload to {name} pending: {why}. {tail}")
        }
    }
}

/// Formats a `VaultQuestion` into `(title, detail, confirm_label)`.
pub fn question_text(q: &VaultQuestion) -> (String, String, String) {
    match q {
        VaultQuestion::DestinationChanged { recorded, current } => (
            "Upload to another destination?".to_owned(),
            format!(
                "This task was merged for {}: {}\nThis repo's vault preference now runs: {}\nNothing is uploaded unless you approve the new destination.",
                recorded.name, recorded.display, current.display
            ),
            "Upload there".to_owned(),
        ),
        VaultQuestion::BranchMoved {
            branch,
            merged_sha,
            current_tip,
            contains_merged,
            vault_name,
        } => {
            let relation = if *contains_merged {
                ", which contains it and more".to_owned()
            } else {
                format!(
                    ", which no longer contains {} (it was reset or rewritten)",
                    short_oid(merged_sha)
                )
            };
            (
                format!("Upload {branch} as it is now?"),
                format!(
                    "{branch} was at {} when this work was merged, and is at {} now{relation}.\nThe upload to {vault_name} would carry {branch} as it is now. Nothing is uploaded unless you confirm.",
                    short_oid(merged_sha),
                    short_oid(current_tip)
                ),
                format!("Upload {}", short_oid(current_tip)),
            )
        }
        VaultQuestion::UncertainLastRun {
            branch,
            merged_sha,
            vault_name,
            why,
            has_verify,
        } => {
            let check_note = if *has_verify {
                "Its helper's check could not settle it. "
            } else {
                "Its helper has no check configured (vault.verify_args). "
            };
            (
                format!("Upload to {vault_name} again?"),
                format!(
                    "The last upload of {branch} at {} did not report a result ({}).\n{check_note}Look at {vault_name} yourself if you can; nothing is uploaded unless you confirm.",
                    short_oid(merged_sha),
                    why.as_deref().unwrap_or("it was interrupted")
                ),
                "Upload again".to_owned(),
            )
        }
    }
}

// =================================================================================================
// Internal path, redaction, and SHA-256 helpers
// =================================================================================================

fn short_oid(sha: &str) -> &str {
    match sha.char_indices().nth(7) {
        Some((idx, _)) => &sha[..idx],
        None => sha,
    }
}

fn sanitize_label(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if (c as u32) < 0x20 || (c as u32) == 0x7f { ' ' } else { c })
        .collect();
    cleaned.trim().chars().take(60).collect()
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn strip_extended(s: &str) -> &str {
    s.strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\"))
        .unwrap_or(s)
}

fn clean_canonical(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    let stripped = strip_extended(&s);
    if stripped.len() == s.len() {
        path
    } else {
        PathBuf::from(stripped)
    }
}

fn path_within(dir: &Path, candidate: &Path) -> bool {
    let norm = |p: &Path| -> String {
        let raw = strip_extended(&p.to_string_lossy()).replace('\\', "/");
        let trimmed = raw.trim_end_matches('/');
        if cfg!(windows) {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_owned()
        }
    };
    let d = norm(dir);
    let c = norm(candidate);
    if d.is_empty() {
        return false;
    }
    c == d || c.strip_prefix(&d).is_some_and(|rest| rest.starts_with('/'))
}

fn quote_display_word(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"@%+=:,./\\-_".contains(&b)
        })
    {
        s.to_owned()
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.trim_start_matches('-').to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("pass")
        || lower.contains("key")
        || lower.contains("auth")
}

fn redact_url_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(scheme_pos) = rest.find("://") {
        let auth_start = scheme_pos + 3;
        out.push_str(&rest[..auth_start]);
        let after_scheme = &rest[auth_start..];
        let auth_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            if let Some((user, _)) = userinfo.split_once(':') {
                out.push_str(user);
                out.push_str(":[REDACTED]@");
            } else {
                out.push_str("[REDACTED]@");
            }
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &after_scheme[auth_end..];
    }
    out.push_str(rest);
    out
}

fn redact_bearer_inline(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("bearer") {
        let start = pos + rel;
        let prev_ok = start == 0
            || !s[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = start + "bearer".len();
        let next_ws_len = s[after..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(char::len_utf8)
            .sum::<usize>();
        if prev_ok && next_ws_len > 0 && after + next_ws_len < s.len() {
            let tok_start = after + next_ws_len;
            let tok_len = s[tok_start..]
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != ';' && *c != ',')
                .map(char::len_utf8)
                .sum::<usize>();
            if tok_len > 0 {
                out.push_str(&s[pos..tok_start]);
                out.push_str("[REDACTED]");
                pos = tok_start + tok_len;
                continue;
            }
        }
        out.push_str(&s[pos..after]);
        pos = after;
    }
    out.push_str(&s[pos..]);
    out
}

fn redact_value_inline(s: &str) -> String {
    redact_bearer_inline(&redact_url_userinfo(s))
}

/// Redacts credential-looking structured arguments before quoting or joining for display.
pub fn redact_display_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push("[REDACTED]".to_owned());
            redact_next = false;
            continue;
        }
        if let Some((k, v)) = arg.split_once('=') {
            if is_secret_key(k) {
                out.push(format!("{k}=[REDACTED]"));
            } else {
                out.push(format!("{k}={}", redact_value_inline(v)));
            }
            continue;
        }
        if (arg.starts_with('-') && is_secret_key(arg)) || arg.eq_ignore_ascii_case("bearer") {
            out.push(arg.clone());
            redact_next = true;
            continue;
        }
        out.push(redact_value_inline(arg));
    }
    out
}

/// Masks credential-looking values in command display strings before showing or recording them.
pub fn redact_display(line: &str) -> String {
    let tokens: Vec<String> = line.split(' ').map(str::to_owned).collect();
    redact_display_args(&tokens).join(" ")
}

/// Pure-Rust FIPS 180-4 SHA-256 returning lowercase hex (keeps `Cargo.toml` dependency-free).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9 + 63) & !63);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
