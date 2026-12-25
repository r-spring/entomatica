//! `entomatica-claude`: the program an editor's Claude Code extension runs in place of `claude`
//! when its `claudeCode.claudeProcessWrapper` setting names it. The extension calls it as
//! `entomatica-claude <real claude> <arguments>`. When a board task is waiting to open in the
//! panel, this adopts it: the session runs in the task's folder, on its account, reports to the
//! board, and gets the task's prompt. Every other call is passed straight through.
//!
//! What a panel start needs (the fresh ticket, its one-time key kept outside the project, the
//! working folder, the sign-in variables, `--settings`, the permission mode, and the first prompt
//! written after the extension's opening line) follows `wrapper/
//! entomatical-claude.js` from r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL
//! version 3, by its LICENSE file).
//! Changed: rewritten in Rust without rewriting the session's output (the original was a Node script);
//! forwards `--model` and `--effort` on the CLI (replacing extension defaults so e.g. `--effort max`
//! is respected by Claude Code) and adopts a known task's `--resume <session>` on a trusted board even
//! after a panel ticket expires or when resumed directly from the panel; and marks the first prompt
//! as the extension marks a typed one, so that the panel titles its own tab (the original read the
//! title from the transcript and told the panel of it). A task set to Bypass permissions is never
//! started in a narrower mode: where the panel does not allow the mode, it is not started.
use crate::board::{Board, Claim, Step, Task};
use crate::session::{checkout, plain};
use crate::{ending, home, provider};
use anyhow::{Context, Result};
use serde_json::json;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

struct Adopted {
    db: Board,
    claim: Claim,
    task: Task,
    cwd: PathBuf,
    prompt: Option<String>,
}

// Why a task set to Bypass permissions does not start in a panel that does not allow the mode. The
// panel says that it does with an option of its own. Without it, it puts a session that was started
// in Bypass back to Manual by itself (read in Claude Code 2.1.358), so asking for the mode is not
// enough. The user's choice is never traded for less (Robert, 2026-12-25), and so neither does the
// conversation open outside the task, in whatever mode the panel is in.
#[derive(Debug)]
struct BypassOff;

impl fmt::Display for BypassOff {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(
            "it is set to Bypass permissions, which Claude's panel does not allow here. Start or resume it from the board, which allows it first, or turn on claudeCode.allowDangerouslySkipPermissions in the editor's settings",
        )
    }
}

impl std::error::Error for BypassOff {}

// The value of an option given as `--name value` or `--name=value`.
fn option<'a>(args: &'a [OsString], name: &str) -> Option<&'a str> {
    let joined = format!("{name}=");
    args.iter().enumerate().find_map(|(i, arg)| {
        let arg = arg.to_str()?;
        if arg == name {
            args.get(i + 1)?.to_str()
        } else {
            arg.strip_prefix(&joined)
        }
    })
}

fn board_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".entomatica").join("board.sqlite3").is_file())
        .map(Path::to_path_buf)
}

// Is this call a panel conversation, and is one of this user's own boards waiting for it?
fn adopt(args: &[OsString]) -> Result<Option<Adopted>> {
    let streams = option(args, "--output-format") == Some("stream-json")
        && option(args, "--input-format") == Some("stream-json");
    if !streams || env::var_os("CLAUDE_CODE_CONFIG_PROBE").is_some() {
        return Ok(None);
    }
    let Some(project) = board_above(&env::current_dir()?.canonicalize()?) else {
        return Ok(None);
    };
    let Some(mut db) = Board::current(&project)? else {
        return Ok(None);
    };
    if !home::trusted(&db)? {
        return Ok(None);
    }
    let resumed = option(args, "--resume");
    let claim = if let Some((id, key)) = db.waiting("claude", resumed)? {
        // The key is kept in the user's own folder, so a ticket that arrived inside a repository
        // opens nothing.
        if !home::key_take(&key, &db, id)? {
            return Ok(None);
        }
        db.take(id, &key)?
    } else if let Some(session_id) = resumed {
        let Some(claim) = db.adopt_resumed("claude", session_id)? else {
            return Ok(None);
        };
        claim
    } else {
        return Ok(None);
    };
    let id = claim.id;
    // From here the task is this process's. Whatever stops the start is recorded on the task, so
    // that it is shown as failed and not as a session that went missing.
    let ready = (|| -> Result<(Task, PathBuf, Option<String>)> {
        let task = db.task(id)?;
        // Before its prompt is taken, which an attempt gives out once.
        if task.permission == "bypass" && !args.iter().any(|a| a == provider::ALLOWS_BYPASS) {
            return Err(BypassOff.into());
        }
        let cwd = plain(&checkout(&db.project, &claim)?);
        let prompt = if resumed.is_none() {
            db.prompt_once(id, claim.attempt)?
        } else {
            None
        };
        Ok((task, cwd, prompt))
    })();
    match ready {
        Ok((task, cwd, prompt)) => Ok(Some(Adopted {
            db,
            claim,
            task,
            cwd,
            prompt,
        })),
        Err(error) => {
            let why = Step { text: format!("Not started: {error:#}"), fold: None };
            let _ = db.stepped(id, claim.attempt, &why);
            let _ = db.finished(&claim, None);
            Err(error.context(format!("task #{id} could not start")))
        }
    }
}

// A wrapper that was set before this one keeps its place in the chain.
fn inner() -> Option<PathBuf> {
    if env::var_os("ENTOMATICA_WRAPPED").is_some() {
        return None;
    }
    let named = std::fs::read_to_string(home::dir().ok()?.join("claude-inner-wrapper")).ok()?;
    let path = PathBuf::from(named.trim());
    let me = env::current_exe().ok()?;
    (path.is_absolute() && path.is_file() && path != me).then_some(path)
}

fn command(real: &OsStr, args: &[OsString]) -> Command {
    let mut command = match inner() {
        Some(wrapper) => {
            let mut c = Command::new(wrapper);
            c.arg(real);
            c
        }
        None => Command::new(real),
    };
    command.args(args).env("ENTOMATICA_WRAPPED", "1");
    command
}

// The editor ends a conversation by ending this process. On Windows that leaves a child running
// unless both are in a job that closes with its last handle, which this process holds until it
// goes.
#[cfg(windows)]
pub(crate) fn end_together(child: &Child) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        process_time: i64,
        job_time: i64,
        flags: u32,
        least_memory: usize,
        most_memory: usize,
        processes: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Extended {
        basic: Basic,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process: usize,
        peak_job: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: u32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }
    const EXTENDED_LIMITS: u32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    let limits = Extended {
        basic: Basic {
            flags: KILL_ON_JOB_CLOSE,
            ..Basic::default()
        },
        ..Extended::default()
    };
    // SAFETY: the structure matches JOBOBJECT_EXTENDED_LIMIT_INFORMATION and outlives the call.
    // The job handle is kept open on purpose until this process ends.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return;
        }
        if SetInformationJobObject(
            job,
            EXTENDED_LIMITS,
            (&raw const limits).cast(),
            size_of::<Extended>() as u32,
        ) != 0
        {
            AssignProcessToJobObject(job, child.as_raw_handle().cast());
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn end_together(_child: &Child) {}

// The same promise on Linux, made before the program starts: when this process goes, the kernel
// asks the program to end. Other Unix systems have no such request, so there a program that
// outlives this process is shown on the board as interrupted until it ends.
#[cfg(target_os = "linux")]
pub(crate) fn end_with_me(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is async-signal-safe and changes only the new process.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn end_with_me(_command: &mut Command) {}

pub(crate) fn wait(mut child: Child) -> Option<i32> {
    loop {
        match child.wait() {
            Ok(status) => return status.code(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

pub(crate) fn code(status: Option<i32>) -> ExitCode {
    ExitCode::from(status.and_then(|n| u8::try_from(n).ok()).unwrap_or(1))
}

// Become the program, so that whatever the editor sends its conversation reaches claude itself.
#[cfg(unix)]
fn pass_through(real: &OsStr, args: &[OsString]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let error = command(real, args).exec();
    eprintln!("entomatica-claude: could not start {}: {error}", real.display());
    ExitCode::from(127)
}

#[cfg(not(unix))]
fn pass_through(real: &OsStr, args: &[OsString]) -> ExitCode {
    match command(real, args).spawn() {
        Ok(child) => {
            end_together(&child);
            code(wait(child))
        }
        Err(e) => {
            eprintln!("entomatica-claude: could not start {}: {e}", real.display());
            ExitCode::from(127)
        }
    }
}

// The arguments for an adopted session: the extension's own, with the task's settings added.
fn arguments(args: &[OsString], adopted: &Adopted) -> Result<Vec<OsString>> {
    let (settings_path, resolved_model) = provider::claude_panel_settings(&adopted.db, &adopted.task)?;
    arguments_with(args, adopted, settings_path, resolved_model)
}

fn arguments_with(
    args: &[OsString],
    adopted: &Adopted,
    settings_path: PathBuf,
    resolved_model: Option<String>,
) -> Result<Vec<OsString>> {
    let mut out: Vec<OsString> = Vec::with_capacity(args.len() + 10);
    let mode = provider::claude_permission(&adopted.task.permission)?;
    let effort = (!adopted.task.effort.is_empty()).then_some(adopted.task.effort.as_str());
    let mut skip = false;
    let mut replaced_mode = false;
    let mut replaced_model = false;
    let mut replaced_effort = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        match (mode, resolved_model.as_deref(), effort, arg.to_str()) {
            (Some(mode), _, _, Some("--permission-mode")) => {
                out.push("--permission-mode".into());
                out.push(mode.into());
                skip = true;
                replaced_mode = true;
            }
            (Some(mode), _, _, Some(text)) if text.starts_with("--permission-mode=") => {
                out.push(format!("--permission-mode={mode}").into());
                replaced_mode = true;
            }
            (_, Some(model), _, Some("--model")) => {
                out.push("--model".into());
                out.push(model.into());
                skip = true;
                replaced_model = true;
            }
            (_, Some(model), _, Some(text)) if text.starts_with("--model=") => {
                out.push(format!("--model={model}").into());
                replaced_model = true;
            }
            (_, _, Some(effort), Some("--effort")) => {
                out.push("--effort".into());
                out.push(effort.into());
                skip = true;
                replaced_effort = true;
            }
            (_, _, Some(effort), Some(text)) if text.starts_with("--effort=") => {
                out.push(format!("--effort={effort}").into());
                replaced_effort = true;
            }
            _ => out.push(arg.clone()),
        }
    }
    if let (Some(mode), false) = (mode, replaced_mode) {
        out.push("--permission-mode".into());
        out.push(mode.into());
    }
    if let (Some(model), false) = (resolved_model.as_deref(), replaced_model) {
        out.push("--model".into());
        out.push(model.into());
    }
    if let (Some(effort), false) = (effort, replaced_effort) {
        out.push("--effort".into());
        out.push(effort.into());
    }
    out.push("--settings".into());
    out.push(settings_path.into());
    // As in a terminal: only a title someone typed names a new conversation.
    if adopted.task.named && option(args, "--resume").is_none() && option(args, "--name").is_none() {
        out.push("--name".into());
        out.push(adopted.task.title.clone().into());
    }
    Ok(out)
}

// A prompt, as one ordinary user message. It carries the mark the extension puts on a prompt typed
// in its own box. The panel names its tab, the way it names any conversation's, only from a prompt
// that has the mark (without it the tab stays "Claude Code"), and shows a message it did not send
// itself only when it has it (read in Claude Code 2.1.358).
fn prompt_line(prompt: &str) -> Vec<u8> {
    let mut line = json!({
        "type": "user",
        "origin": { "kind": "human" },
        "message": { "role": "user", "content": prompt },
    })
    .to_string()
    .into_bytes();
    line.push(b'\n');
    line
}

// Claude's input. The editor's lines go in as they come, and between two of them what the board has
// for the session.
struct Input<W> {
    to: W,
    // The task's prompt, until the editor's opening line is in.
    first: Option<Vec<u8>>,
    // The last thing that went in ended a line. False until the opening line is in.
    whole: bool,
}

impl<W: Write> Input<W> {
    // The first prompt goes in right after the extension's own opening line, so that it arrives
    // once the session is set up.
    fn forward(&mut self, mut chunk: &[u8]) -> io::Result<()> {
        if let Some(at) = self.first.as_ref().and_then(|_| chunk.iter().position(|b| *b == b'\n')) {
            let (head, rest) = chunk.split_at(at + 1);
            self.to.write_all(head)?;
            if let Some(prompt) = self.first.take() {
                self.to.write_all(&prompt)?;
            }
            self.whole = true;
            chunk = rest;
        }
        if let Some(last) = chunk.last() {
            self.to.write_all(chunk)?;
            self.whole = *last == b'\n';
        }
        self.to.flush()
    }

    // A line the user left for the session in the board, as their next prompt. It is taken from the
    // board only once it can go in.
    fn give(&mut self, left: impl FnOnce() -> Option<String>) -> io::Result<()> {
        if let Some(text) = self.whole.then(left).flatten() {
            self.to.write_all(&prompt_line(&text))?;
            self.to.flush()?;
        }
        Ok(())
    }
}

fn adopted_run(real: &OsStr, args: &[OsString], adopted: Adopted) -> Result<ExitCode> {
    let started = (|| -> Result<Child> {
        let (set, unset) = provider::environment(&adopted.db, &adopted.task)?;
        let mut command = command(real, &arguments(args, &adopted)?);
        command
            .current_dir(&adopted.cwd)
            .stdin(Stdio::piped())
            .envs(set);
        for name in unset {
            command.env_remove(name);
        }
        end_with_me(&mut command);
        command
            .spawn()
            .with_context(|| format!("could not start {}", real.display()))
    })();
    let mut child = match started {
        Ok(child) => child,
        Err(error) => {
            // The task was taken for this start, so say plainly that it did not happen.
            let _ = adopted.db.finished(&adopted.claim, None);
            return Err(error);
        }
    };
    end_together(&child);
    if let Err(error) = adopted.db.running(&adopted.claim, child.id(), true) {
        eprintln!("entomatica-claude: could not record the process. {error:#}");
    }
    // A stop the user asks for with  stop ID  is looked for in the board while claude runs.
    if let Err(error) = adopted.db.listens(&adopted.claim, "claude") {
        eprintln!("entomatica-claude: the board cannot be told that this conversation takes a stop. {error:#}");
    }
    if let Err(error) = adopted.db.takes_lines(&adopted.claim) {
        eprintln!("entomatica-claude: the board cannot be told that this conversation takes a line. {error:#}");
    }
    let Some(to) = child.stdin.take() else {
        // Cannot happen with a piped input. Wait for the program all the same.
        let status = wait(child);
        let _ = adopted.db.finished(&adopted.claim, status);
        return Ok(code(status));
    };
    let input = Arc::new(Mutex::new(Some(Input {
        to,
        first: adopted.prompt.as_deref().map(prompt_line),
        whole: false,
    })));
    let editors = Arc::clone(&input);
    thread::spawn(move || {
        let mut from = io::stdin().lock();
        let mut buffer = [0u8; 16384];
        loop {
            let n = match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut input = editors.lock().unwrap_or_else(PoisonError::into_inner);
            if input.as_mut().is_none_or(|input| input.forward(&buffer[..n]).is_err()) {
                break;
            }
        }
        // Dropping the pipe tells claude that the editor has closed the conversation.
        *editors.lock().unwrap_or_else(PoisonError::into_inner) = None;
    });
    let Adopted { mut db, claim, .. } = adopted;
    // Not while the editor's own words are going in: the wait has a stop to look for too.
    let give = |db: &Board| {
        if let Ok(mut input) = input.try_lock() {
            if let Some(input) = input.as_mut() {
                let _ = input.give(|| db.line_left(claim.id, claim.attempt).ok().flatten());
            }
        }
    };
    let (status, end) = match ending::wait(&db, &claim, &mut child, false, give) {
        Ok(waited) => waited,
        Err(_) => (wait(child), ending::End::Exited),
    };
    // The conversation is over either way. Ending claude is what makes the editor's panel show
    // it as ended. A store too busy to record it leaves the task for the user to resolve.
    let recorded = if end == ending::End::Asked {
        let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::STOPPED.to_owned(), fold: None });
        db.ended(&claim, status, Some("stopped: you asked with entomatica stop"))
    } else {
        db.finished(&claim, status)
    };
    if let Err(error) = recorded {
        eprintln!("entomatica-claude: could not record the end of the session. {error:#}");
    }
    Ok(code(status))
}

pub fn claude() -> ExitCode {
    let all: Vec<OsString> = env::args_os().skip(1).collect();
    let Some((real, args)) = all.split_first() else {
        eprintln!(
            "entomatica-claude is run by the Claude Code extension, as  entomatica-claude CLAUDE ARGUMENTS..."
        );
        return ExitCode::from(2);
    };
    // Whatever goes wrong while looking for a task, the editor's conversation must still open.
    match adopt(args) {
        Ok(Some(adopted)) => {
            let (id, claimed) = (adopted.task.id, adopted.claim.attempt);
            match adopted_run(real, args, adopted) {
                Ok(code) => code,
                // The task is marked failed. The editor's own conversation still opens.
                Err(error) => {
                    eprintln!("entomatica-claude: task #{id} (attempt {claimed}): {error:#}");
                    pass_through(real, args)
                }
            }
        }
        Ok(None) => pass_through(real, args),
        Err(error) => {
            eprintln!("entomatica-claude: {error:#}");
            if error.is::<BypassOff>() {
                return ExitCode::FAILURE;
            }
            pass_through(real, args)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;

    // A session whose owner went without a word is over once its program has gone too, and nobody is
    // asked. It is lost, for the user to confirm, only where that cannot be told.
    #[test]
    fn a_session_ended_with_its_editor_settles_by_itself_and_can_be_adopted_again() {
        // A process number no system gives out.
        const GONE: u32 = i32::MAX as u32;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home_dir = root.join("home");
        let project = root.join("repo");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let prev_home = env::var_os("ENTOMATICA_HOME");
        env::set_var("ENTOMATICA_HOME", &home_dir);

        let res = (|| -> Result<()> {
            Board::init(&project, 9)?;
            let mut db = Board::open(&project)?;
            let add = |db: &mut Board, provider: &str, place: &str| {
                db.add(
                    Some("Left"),
                    true,
                    false,
                    &Fields {
                        provider: Some(provider.to_owned()),
                        place: Some(place.to_owned()),
                        prompt: Some("Go".to_owned()),
                        ..Fields::default()
                    },
                )
            };
            // The owner goes: its claim is dropped, and nothing says how the session ended.
            let leave = |db: &Board, claim: Claim, pid: u32| db.running(&claim, pid, true);

            // The editor brings the conversation back before anyone has read the board.
            let id = add(&mut db, "claude", "panel")?;
            let claim = db.claim(Some(id))?;
            db.set_session(id, "sess-left")?;
            leave(&db, claim, GONE)?;
            let claim = db.adopt_resumed("claude", "sess-left")?.expect("the ended session to be adopted");
            assert_eq!((claim.id, claim.attempt), (id, 2));

            // One it brought back is known as the panel's own, and settles as any other.
            leave(&db, claim, GONE)?;
            assert_eq!(db.task(id)?.state, "review");
            let last = db.events(Some(id), 0, 100)?.pop().map(|e| e.data);
            assert_eq!(last.as_deref(), Some("the editor closed the conversation"));

            // While its program runs it is lost, and is not started a second time.
            let claim = db.adopt_resumed("claude", "sess-left")?.expect("the settled session to be adopted");
            leave(&db, claim, std::process::id())?;
            assert_eq!(db.task(id)?.state, "interrupted");
            assert!(db.adopt_resumed("claude", "sess-left")?.is_none());

            // A terminal's settles too. When it ended is not known, so its usage is not guessed.
            let id = add(&mut db, "claude", "terminal")?;
            let claim = db.claim(Some(id))?;
            leave(&db, claim, GONE)?;
            assert_eq!(db.task(id)?.state, "review");
            assert!(db.runs()?.iter().filter(|r| r.task == id).all(|r| r.lost && r.ended.is_some()));

            // These run in the app's own server, which outlives the process that owned the task.
            for provider in ["codex", "grok", "antigravity"] {
                let id = add(&mut db, provider, "panel")?;
                let claim = db.claim(Some(id))?;
                leave(&db, claim, GONE)?;
                assert_eq!(db.task(id)?.state, "interrupted", "{provider}");
            }
            Ok(())
        })();

        match prev_home {
            Some(v) => env::set_var("ENTOMATICA_HOME", v),
            None => env::remove_var("ENTOMATICA_HOME"),
        }
        res.unwrap();
    }

    #[test]
    fn arguments_replace_model_effort_and_permission_mode_and_adopt_resumed_without_ticket() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home_dir = root.join("home");
        let project = root.join("repo");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let prev_home = env::var_os("ENTOMATICA_HOME");
        env::set_var("ENTOMATICA_HOME", &home_dir);

        let res = (|| -> Result<()> {
            Board::init(&project, 2)?;
            let mut db = Board::open(&project)?;
            let id = db.add(
                Some("Resume panel test"),
                true,
                false,
                &Fields {
                    provider: Some("claude".to_owned()),
                    model: Some("claude-opus-5-6".to_owned()),
                    effort: Some("max".to_owned()),
                    permission: Some("edits".to_owned()),
                    place: Some("panel".to_owned()),
                    prompt: Some("Go".to_owned()),
                    ..Fields::default()
                },
            )?;
            let claim1 = db.claim(Some(id))?;
            db.set_session(id, "sess-resume-42")?;
            db.finished(&claim1, Some(0))?;
            drop(claim1);
            assert_eq!(db.task(id)?.state, "review");

            // Even without a waiting ticket, adopting by --resume session id claims the task.
            let claim2 = db
                .adopt_resumed("claude", "sess-resume-42")?
                .expect("expected review task to be adopted by session id");
            assert_eq!(claim2.id, id);
            assert_eq!(claim2.attempt, 2);
            // A second resume while owned must not steal the active session.
            assert!(db.adopt_resumed("claude", "sess-resume-42")?.is_none());

            let task = db.task(id)?;
            let adopted = Adopted {
                db,
                claim: claim2,
                task,
                cwd: project.clone(),
                prompt: None,
            };
            let raw: Vec<OsString> = [
                "--output-format",
                "stream-json",
                "--input-format",
                "stream-json",
                "--resume",
                "sess-resume-42",
                "--permission-mode=default",
                "--model",
                "claude-sonnet-4-5",
                "--effort=medium",
            ]
            .into_iter()
            .map(OsString::from)
            .collect();
            let built: Vec<String> = arguments_with(
                &raw,
                &adopted,
                project.join("task-1.claude.json"),
                Some("claude-opus-5-6".to_owned()),
            )?
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
            assert!(built.iter().any(|a| a == "--permission-mode=acceptEdits"), "{built:?}");
            assert!(built.windows(2).any(|w| w == ["--model", "claude-opus-5-6"]), "{built:?}");
            assert!(!built.iter().any(|a| a == "claude-sonnet-4-5"), "{built:?}");
            assert!(built.iter().any(|a| a == "--effort=max"), "{built:?}");
            assert!(!built.iter().any(|a| a == "--effort=medium"), "{built:?}");
            assert!(!built.iter().any(|a| a == "--name"), "resumed session should not pass --name: {built:?}");
            Ok(())
        })();

        match prev_home {
            Some(v) => env::set_var("ENTOMATICA_HOME", v),
            None => env::remove_var("ENTOMATICA_HOME"),
        }
        res.unwrap();
    }
}
