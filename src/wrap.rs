//! `entomatica-claude`: wrapper run by Claude Code extension (`claudeCode.claudeProcessWrapper`).
//! Adopts a waiting panel task (folder, account, board reporting, first prompt) or passes through.
//!
//! Adapted from `wrapper/entomatical-claude.js` in r-spring/entomatical `development/entomatica`
//! at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). Changed: rewritten in Rust without
//! rewriting session output; forwards `--model` and `--effort`; adopts `--resume <session>` on a
//! trusted board after ticket expiry or direct panel resume; marks first prompt as human-origin
//! for native tab titling; refuses to start Bypass-permissions tasks when panel disallows bypass.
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

struct Adopted { db: Board, claim: Claim, task: Task, cwd: PathBuf, prompt: Option<String> }

#[derive(Debug)]
struct BypassOff;
impl fmt::Display for BypassOff {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("it is set to Bypass permissions, which Claude's panel does not allow here. Start or resume it from the board, which allows it first, or turn on claudeCode.allowDangerouslySkipPermissions in the editor's settings")
    }
}
impl std::error::Error for BypassOff {}

fn option<'a>(args: &'a [OsString], name: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| {
        let s = a.to_str()?;
        if s == name { args.get(i + 1)?.to_str() } else { s.strip_prefix(name).and_then(|r| r.strip_prefix('=')) }
    })
}

fn adopt(args: &[OsString]) -> Result<Option<Adopted>> {
    if option(args, "--output-format") != Some("stream-json") || option(args, "--input-format") != Some("stream-json") || env::var_os("CLAUDE_CODE_CONFIG_PROBE").is_some() {
        return Ok(None);
    }
    let cwd = env::current_dir()?.canonicalize()?;
    let Some(project) = cwd.ancestors().find(|d| d.join(".entomatica").join("board.sqlite3").is_file()).map(Path::to_path_buf) else { return Ok(None) };
    let Some(mut db) = Board::current(&project)? else { return Ok(None) };
    if !home::trusted(&db)? { return Ok(None); }
    let resumed = option(args, "--resume");
    let claim = if let Some((id, key)) = db.waiting("claude", resumed)? {
        if !home::key_take(&key, &db, id)? { return Ok(None); }
        db.take(id, &key)?
    } else if let Some(sid) = resumed {
        let Some(c) = db.adopt_resumed("claude", sid)? else { return Ok(None) };
        c
    } else { return Ok(None) };
    let id = claim.id;
    let ready = (|| -> Result<(Task, PathBuf, Option<String>)> {
        let task = db.task(id)?;
        if task.permission == "bypass" && !args.iter().any(|a| a == provider::ALLOWS_BYPASS) { return Err(BypassOff.into()); }
        let cwd = plain(&checkout(&db.project, &claim)?);
        let prompt = if resumed.is_none() { db.prompt_once(id, claim.attempt)? } else { None };
        Ok((task, cwd, prompt))
    })();
    match ready {
        Ok((task, cwd, prompt)) => Ok(Some(Adopted { db, claim, task, cwd, prompt })),
        Err(error) => {
            let _ = db.stepped(id, claim.attempt, &Step { text: format!("Not started: {error:#}"), fold: None });
            let _ = db.finished(&claim, None);
            Err(error.context(format!("task #{id} could not start")))
        }
    }
}

fn command(real: &OsStr, args: &[OsString]) -> Command {
    let inner = (env::var_os("ENTOMATICA_WRAPPED").is_none()).then(|| -> Option<PathBuf> {
        let path = PathBuf::from(std::fs::read_to_string(home::dir().ok()?.join("claude-inner-wrapper")).ok()?.trim());
        (path.is_absolute() && path.is_file() && path != env::current_exe().ok()?).then_some(path)
    }).flatten();
    let mut cmd = match inner { Some(w) => { let mut c = Command::new(w); c.arg(real); c } None => Command::new(real) };
    cmd.args(args).env("ENTOMATICA_WRAPPED", "1");
    cmd
}

#[cfg(windows)]
pub(crate) fn end_together(child: &Child) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)] #[derive(Default)] struct Basic { t1: i64, t2: i64, flags: u32, m1: usize, m2: usize, procs: u32, aff: usize, prio: u32, sched: u32 }
    #[repr(C)] #[derive(Default)] struct Extended { basic: Basic, io: [u64; 6], pm: usize, jm: usize, ppm: usize, pjm: usize }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attr: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: u32, info: *const c_void, size: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, proc: *mut c_void) -> i32;
    }
    let limits = Extended { basic: Basic { flags: 0x2000, ..Basic::default() }, ..Extended::default() };
    // SAFETY: matches JOBOBJECT_EXTENDED_LIMIT_INFORMATION; job handle kept until process exit.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if !job.is_null() && SetInformationJobObject(job, 9, (&raw const limits).cast(), size_of::<Extended>() as u32) != 0 {
            AssignProcessToJobObject(job, child.as_raw_handle().cast());
        }
    }
}
#[cfg(not(windows))]
pub(crate) fn end_together(_child: &Child) {}

#[cfg(target_os = "linux")]
pub(crate) fn end_with_me(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is async-signal-safe and changes only the new process.
    unsafe { command.pre_exec(|| { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM); Ok(()) }); }
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn end_with_me(_command: &mut Command) {}

pub(crate) fn wait(mut child: Child) -> Option<i32> {
    loop {
        match child.wait() {
            Ok(s) => return s.code(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}
pub(crate) fn code(status: Option<i32>) -> ExitCode { ExitCode::from(status.and_then(|n| u8::try_from(n).ok()).unwrap_or(1)) }

fn pass_through(real: &OsStr, args: &[OsString]) -> ExitCode {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = command(real, args).exec();
        eprintln!("entomatica-claude: could not start {}: {e}", real.display());
        ExitCode::from(127)
    }
    #[cfg(not(unix))]
    match command(real, args).spawn() {
        Ok(child) => { end_together(&child); code(wait(child)) }
        Err(e) => { eprintln!("entomatica-claude: could not start {}: {e}", real.display()); ExitCode::from(127) }
    }
}

fn arguments_with(args: &[OsString], adopted: &Adopted, settings_path: PathBuf, resolved_model: Option<String>) -> Result<Vec<OsString>> {
    let mut out = Vec::with_capacity(args.len() + 10);
    let mut overrides = [
        ("--permission-mode", provider::claude_permission(&adopted.task.permission)?, false),
        ("--model", resolved_model.as_deref(), false),
        ("--effort", (!adopted.task.effort.is_empty()).then_some(adopted.task.effort.as_str()), false),
    ];
    let mut skip = false;
    for arg in args {
        if std::mem::take(&mut skip) { continue; }
        let mut replaced = false;
        if let Some(text) = arg.to_str() {
            for (flag, value, seen) in &mut overrides {
                let Some(val) = *value else { continue };
                if text == *flag {
                    out.extend([OsString::from(*flag), OsString::from(val)]);
                    (skip, *seen, replaced) = (true, true, true);
                    break;
                } else if text.strip_prefix(*flag).is_some_and(|r| r.starts_with('=')) {
                    out.push(format!("{flag}={val}").into());
                    (*seen, replaced) = (true, true);
                    break;
                }
            }
        }
        if !replaced { out.push(arg.clone()); }
    }
    for (flag, value, seen) in overrides {
        if let (Some(val), false) = (value, seen) { out.extend([OsString::from(flag), OsString::from(val)]); }
    }
    out.extend([OsString::from("--settings"), settings_path.into()]);
    if adopted.task.named && option(args, "--resume").is_none() && option(args, "--name").is_none() {
        out.extend([OsString::from("--name"), adopted.task.title.clone().into()]);
    }
    Ok(out)
}

fn prompt_line(prompt: &str) -> Vec<u8> {
    let mut b = json!({"type":"user","origin":{"kind":"human"},"message":{"role":"user","content":prompt}}).to_string().into_bytes();
    b.push(b'\n');
    b
}

struct Input<W> { to: W, first: Option<Vec<u8>>, whole: bool }
impl<W: Write> Input<W> {
    fn forward(&mut self, mut chunk: &[u8]) -> io::Result<()> {
        if let Some(at) = self.first.as_ref().and_then(|_| chunk.iter().position(|&b| b == b'\n')) {
            let (head, rest) = chunk.split_at(at + 1);
            self.to.write_all(head)?;
            if let Some(p) = self.first.take() { self.to.write_all(&p)?; }
            self.whole = true;
            chunk = rest;
        }
        if let Some(&last) = chunk.last() { self.to.write_all(chunk)?; self.whole = last == b'\n'; }
        self.to.flush()
    }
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
        let (settings, model) = provider::claude_panel_settings(&adopted.db, &adopted.task)?;
        let mut cmd = command(real, &arguments_with(args, &adopted, settings, model)?);
        cmd.current_dir(&adopted.cwd).stdin(Stdio::piped()).envs(set);
        for name in unset { cmd.env_remove(name); }
        end_with_me(&mut cmd);
        cmd.spawn().with_context(|| format!("could not start {}", real.display()))
    })();
    let mut child = match started {
        Ok(c) => c,
        Err(e) => { let _ = adopted.db.finished(&adopted.claim, None); return Err(e); }
    };
    end_together(&child);
    if let Err(e) = adopted.db.running(&adopted.claim, child.id(), true) { eprintln!("entomatica-claude: could not record the process. {e:#}"); }
    if let Err(e) = adopted.db.listens(&adopted.claim, "claude") { eprintln!("entomatica-claude: the board cannot be told that this conversation takes a stop. {e:#}"); }
    if let Err(e) = adopted.db.takes_lines(&adopted.claim) { eprintln!("entomatica-claude: the board cannot be told that this conversation takes a line. {e:#}"); }
    let Some(to) = child.stdin.take() else {
        let st = wait(child);
        let _ = adopted.db.finished(&adopted.claim, st);
        return Ok(code(st));
    };
    let input = Arc::new(Mutex::new(Some(Input { to, first: adopted.prompt.as_deref().map(prompt_line), whole: false })));
    let editors = Arc::clone(&input);
    thread::spawn(move || {
        let (mut from, mut buf) = (io::stdin().lock(), [0u8; 16384]);
        while let Ok(n @ 1..) = from.read(&mut buf) {
            let mut guard = editors.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.as_mut().is_none_or(|i| i.forward(&buf[..n]).is_err()) { break; }
        }
        *editors.lock().unwrap_or_else(PoisonError::into_inner) = None;
    });
    let Adopted { mut db, claim, .. } = adopted;
    let give = |db: &Board| {
        if let Ok(mut guard) = input.try_lock() {
            if let Some(i) = guard.as_mut() { let _ = i.give(|| db.line_left(claim.id, claim.attempt).ok().flatten()); }
        }
    };
    let (status, end) = ending::wait(&db, &claim, &mut child, false, give).unwrap_or_else(|_| (wait(child), ending::End::Exited));
    let recorded = if end == ending::End::Asked {
        let _ = db.stepped(claim.id, claim.attempt, &Step { text: ending::STOPPED.to_owned(), fold: None });
        db.ended(&claim, status, Some("stopped: you asked with entomatica stop"))
    } else { db.finished(&claim, status) };
    if let Err(e) = recorded { eprintln!("entomatica-claude: could not record the end of the session. {e:#}"); }
    Ok(code(status))
}

pub fn claude() -> ExitCode {
    let all: Vec<OsString> = env::args_os().skip(1).collect();
    let Some((real, args)) = all.split_first() else {
        eprintln!("entomatica-claude is run by the Claude Code extension, as  entomatica-claude CLAUDE ARGUMENTS...");
        return ExitCode::from(2);
    };
    match adopt(args) {
        Ok(Some(adopted)) => {
            let (id, att) = (adopted.task.id, adopted.claim.attempt);
            adopted_run(real, args, adopted).unwrap_or_else(|e| { eprintln!("entomatica-claude: task #{id} (attempt {att}): {e:#}"); pass_through(real, args) })
        }
        Ok(None) => pass_through(real, args),
        Err(e) => { eprintln!("entomatica-claude: {e:#}"); if e.is::<BypassOff>() { ExitCode::FAILURE } else { pass_through(real, args) } }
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

            // Antigravity in a terminal runs its own process and settles when that PID exits.
            let id = add(&mut db, "antigravity", "terminal")?;
            let claim = db.claim(Some(id))?;
            leave(&db, claim, GONE)?;
            assert_eq!(db.task(id)?.state, "review", "antigravity terminal");

            // Codex and Grok panels record their relay's server PID: dead settles to review, alive stays interrupted.
            for provider in ["codex", "grok"] {
                let id = add(&mut db, provider, "panel")?;
                let claim = db.claim(Some(id))?;
                leave(&db, claim, GONE)?;
                assert_eq!(db.task(id)?.state, "review", "{provider} dead server");

                let id_live = add(&mut db, provider, "panel")?;
                let claim_live = db.claim(Some(id_live))?;
                leave(&db, claim_live, std::process::id())?;
                assert_eq!(db.task(id_live)?.state, "interrupted", "{provider} live server");
            }

            // A task whose watcher died before recording a PID settles to review automatically too.
            let id_nopid = add(&mut db, "claude", "terminal")?;
            let _claim_nopid = db.claim(Some(id_nopid))?;
            drop(_claim_nopid);
            assert_eq!(db.task(id_nopid)?.state, "review", "unrecorded pid");

            // Antigravity's panel runs in its own extension server; the editor checks trajectory status.
            let id = add(&mut db, "antigravity", "panel")?;
            let claim = db.claim(Some(id))?;
            leave(&db, claim, GONE)?;
            assert_eq!(db.task(id)?.state, "interrupted", "antigravity panel");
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
