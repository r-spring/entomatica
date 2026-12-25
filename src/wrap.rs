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
//! Changed: rewritten in Rust without rewriting the session's output (the original was a Node script).
use crate::board::{Board, Claim, Step, Task};
use crate::session::{checkout, plain};
use crate::{ending, home, provider};
use anyhow::{Context, Result};
use serde_json::json;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;

struct Adopted {
    db: Board,
    claim: Claim,
    task: Task,
    cwd: PathBuf,
    prompt: Option<String>,
}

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
    let Some((id, key)) = db.waiting("claude", resumed)? else {
        return Ok(None);
    };
    // The key is kept in the user's own folder, so a ticket that arrived inside a repository
    // opens nothing.
    if !home::key_take(&key, &db, id)? {
        return Ok(None);
    }
    let claim = db.take(id, &key)?;
    // From here the task is this process's. Whatever stops the start is recorded on the task, so
    // that it is shown as failed and not as a session that went missing.
    let ready = (|| -> Result<(Task, PathBuf, Option<String>)> {
        let task = db.task(id)?;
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
    let mut out: Vec<OsString> = Vec::with_capacity(args.len() + 6);
    let allowed = args
        .iter()
        .any(|a| a == "--allow-dangerously-skip-permissions");
    // Asking for no checks at all needs the editor's own setting to allow it as well.
    let mode = provider::claude_permission(&adopted.task.permission)?
        .filter(|mode| *mode != "bypassPermissions" || allowed);
    let mut skip = false;
    let mut replaced = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        match (mode, arg.to_str()) {
            (Some(mode), Some("--permission-mode")) => {
                out.push("--permission-mode".into());
                out.push(mode.into());
                skip = true;
                replaced = true;
            }
            (Some(mode), Some(text)) if text.starts_with("--permission-mode=") => {
                out.push(format!("--permission-mode={mode}").into());
                replaced = true;
            }
            _ => out.push(arg.clone()),
        }
    }
    if let (Some(mode), false) = (mode, replaced) {
        out.push("--permission-mode".into());
        out.push(mode.into());
    }
    out.push("--settings".into());
    out.push(provider::claude_settings(&adopted.db, &adopted.task, true)?.into());
    // As in a terminal: only a title someone typed names a new conversation.
    if adopted.task.named && option(args, "--resume").is_none() && option(args, "--name").is_none() {
        out.push("--name".into());
        out.push(adopted.task.title.clone().into());
    }
    Ok(out)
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
    let Some(mut to) = child.stdin.take() else {
        // Cannot happen with a piped input. Wait for the program all the same.
        let status = wait(child);
        let _ = adopted.db.finished(&adopted.claim, status);
        return Ok(code(status));
    };
    // The first prompt goes in right after the extension's own opening line, as one ordinary
    // user message, so that it arrives once the session is set up. It carries the mark the
    // extension puts on a prompt typed in its own box: the panel names its tab, the way it names
    // any conversation's, only from a prompt that has it. Without it the tab stays "Claude Code".
    let mut first = adopted
        .prompt
        .as_ref()
        .map(|prompt| {
            let mut line = json!({
                "type": "user",
                "origin": { "kind": "human" },
                "message": { "role": "user", "content": prompt },
            })
            .to_string()
            .into_bytes();
            line.push(b'\n');
            line
        });
    thread::spawn(move || {
        let mut from = io::stdin().lock();
        let mut buffer = [0u8; 16384];
        loop {
            let n = match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut chunk = &buffer[..n];
            if let Some(at) = first
                .as_ref()
                .and_then(|_| chunk.iter().position(|b| *b == b'\n'))
            {
                let (head, rest) = chunk.split_at(at + 1);
                if to.write_all(head).is_err() {
                    break;
                }
                if let Some(message) = first.take() {
                    if to.write_all(&message).is_err() {
                        break;
                    }
                }
                chunk = rest;
            }
            if to.write_all(chunk).is_err() || to.flush().is_err() {
                break;
            }
        }
        // Dropping the pipe tells claude that the editor has closed the conversation.
    });
    let Adopted { mut db, claim, .. } = adopted;
    let (status, end) = match ending::wait(&db, &claim, &mut child, false) {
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
            pass_through(real, args)
        }
    }
}
