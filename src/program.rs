//! Programs are started by their full path from PATH, never from a task's folder. Adapted in
//! behaviour from `src/program.ts` (r-spring/entomatical `development/entomatica`
//! at 1a7e7f0, GNU GPL version 3 by its LICENSE file); the code is new.
use anyhow::{bail, ensure, Context, Result};
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

fn is_program(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn endings(name: &Path) -> Vec<OsString> {
    if cfg!(windows) && name.extension().is_none() {
        let listed = env::var_os("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        return listed
            .to_string_lossy()
            .split(';')
            .filter(|e| e.starts_with('.') && e.len() > 1)
            .map(|e| OsString::from(e.to_ascii_lowercase()))
            .collect();
    }
    vec![OsString::new()]
}

/// The full path of a program the user named. A bare name is searched for on PATH only: the
/// current folder and relative PATH entries are skipped, so a checkout cannot supply its own
/// `claude` or `git`. A name with a folder in it is the user's own explicit choice.
pub fn find(name: &OsStr) -> Result<PathBuf> {
    ensure!(!name.is_empty(), "Specify a program");
    let given = Path::new(name);
    if given.components().count() > 1 || given.is_absolute() {
        let full = env::current_dir()?.join(given);
        ensure!(is_program(&full), "{} is not a program", full.display());
        return Ok(full);
    }
    let endings = endings(given);
    for folder in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        if !folder.is_absolute() {
            continue;
        }
        for ending in &endings {
            let mut file = name.to_os_string();
            file.push(ending);
            let full = folder.join(file);
            if is_program(&full) {
                return Ok(full);
            }
        }
    }
    bail!(
        "{} was not found on PATH. Install it or give its full path",
        given.display()
    )
}

/// What to hand a terminal to run this program. A Windows batch file needs the command
/// interpreter, which reads its own meaning into quotes and symbols, so only plain arguments go
/// through it.
pub fn line(program: &Path, args: &[String]) -> Result<(String, Vec<String>)> {
    let text = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .with_context(|| format!("{} is not a name this command can pass on", p.display()))
    };
    let batch = cfg!(windows)
        && program
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !batch {
        return Ok((text(program)?, args.to_vec()));
    }
    let plain = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || "\"%^&|<>!()".contains(c));
    ensure!(
        args.iter().all(|a| plain(a)),
        "{} is a batch file, which cannot take these arguments safely. Name the program it starts, or use run",
        program.display()
    );
    let shell = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is not set")?)
        .join("System32")
        .join("cmd.exe");
    ensure!(shell.is_absolute() && is_program(&shell), "cmd.exe was not found");
    let mut all = vec!["/d".to_owned(), "/c".to_owned(), text(program)?];
    all.extend(args.iter().cloned());
    Ok((text(&shell)?, all))
}

/// Start a program without a console window on Windows, and as before elsewhere. Only for a
/// program whose input and output are all this command's own: captured, piped or nothing. A
/// program Windows starts for a command that has no console of its own (one an editor or a
/// launcher runs, or a session's holder) is otherwise given a new console, and a new window on
/// the user's desktop. A program given this has a console of its own, so output it was to write
/// to the user's terminal would show nowhere.
pub(crate) fn windowless(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Whether this process has a console of its own to show a program's output in. A process an
/// editor or a launcher starts on Windows has none, and a program it starts must then be given
/// `windowless`. Elsewhere there is no console window to make, so the answer is always yes.
#[cfg_attr(unix, allow(dead_code))]
pub(crate) fn has_console() -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleWindow() -> *mut c_void;
        }
        // SAFETY: the call takes nothing and gives a plain value.
        unsafe { !GetConsoleWindow().is_null() }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// The process that started this one, by its number. None when it cannot be told.
pub(crate) fn parent_id() -> Option<u32> {
    above(1).first().map(|(process, _)| *process)
}

/// The processes above this one, the one that started it first, at most `most` of them: the number
/// of each, and what it runs (on Windows its program's file name, on Linux its command line). On
/// Windows from the system's list of processes, elsewhere from the kernel.
pub(crate) fn above(most: usize) -> Vec<(u32, String)> {
    #[cfg(unix)]
    {
        let mut found: Vec<(u32, String)> = Vec::new();
        let mut next = Some(std::os::unix::process::parent_id());
        while let Some(process) = next.filter(|p| *p > 0 && found.len() < most) {
            let runs = std::fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            found.push((process, String::from_utf8_lossy(&runs).replace('\0', " ")));
            #[cfg(target_os = "linux")]
            {
                next = stat(process as libc::pid_t).and_then(|(parent, _)| u32::try_from(parent).ok());
            }
            #[cfg(not(target_os = "linux"))]
            {
                next = None;
            }
        }
        found
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[repr(C)]
        struct Entry {
            size: u32,
            usage: u32,
            process: u32,
            heap: usize,
            module: u32,
            threads: u32,
            parent: u32,
            priority: i32,
            flags: u32,
            exe: [u16; 260],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> *mut c_void;
            fn Process32FirstW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
            fn Process32NextW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        const PROCESSES: u32 = 0x2;
        let mut all = std::collections::HashMap::new();
        // SAFETY: the entry is the size the calls are told it is, and the snapshot is closed once.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(PROCESSES, 0);
            if snapshot.is_null() || snapshot as isize == -1 {
                return Vec::new();
            }
            let mut entry: Entry = std::mem::zeroed();
            entry.size = size_of::<Entry>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let end = entry.exe.iter().position(|c| *c == 0).unwrap_or(entry.exe.len());
                all.insert(entry.process, (entry.parent, String::from_utf16_lossy(&entry.exe[..end])));
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        let mut found: Vec<(u32, String)> = Vec::new();
        let mut next = all.get(&std::process::id()).map(|(parent, _)| *parent);
        while let Some(process) = next.filter(|_| found.len() < most) {
            let (parent, runs) = all.get(&process).cloned().unzip();
            found.push((process, runs.unwrap_or_default()));
            next = parent;
        }
        found
    }
}

/// End a program and what it started. On Windows that is the program's tree. Elsewhere it is the
/// program's process group, when `group` says the program was started as the leader of its own.
pub(crate) fn end_tree(child: &mut std::process::Child, group: bool) {
    #[cfg(windows)]
    {
        use std::process::{Command, Stdio};
        let _ = group;
        let system = env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32").join("taskkill.exe"));
        let taskkill = system.filter(|p| p.is_absolute() && is_program(p)).or_else(|| find(OsStr::new("taskkill")).ok());
        if let Some(taskkill) = taskkill {
            let _ = windowless(&mut Command::new(taskkill))
                .args(["/PID", &child.id().to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(unix)]
    if group {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: kill only sends a signal; a negative id names the program's own group.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// End a program that runs in the foreground of a terminal, or for an editor's panel, and
/// everything it started, and wait for it. Returns its exit code, if it had one.
///
/// Elsewhere than Windows the program and what it started are asked to end with a hang-up, as a
/// closing terminal asks them, and whatever is left after `patience` is killed. On Linux what
/// it started is found by its parent in `/proc`, and a process is signalled only while it is the
/// one that was found (the same number and the same start time); elsewhere only the program.
///
/// Windows has no request a program sharing this command's console can be sent without this
/// command getting it too. So the program is given `patience` to end by itself, which it does
/// when the system has already asked it (a closing console), and then its tree is ended at once,
/// as a held session's is.
pub(crate) fn end_patiently(child: &mut std::process::Child, patience: std::time::Duration) -> Option<i32> {
    use std::time::Instant;
    let gone = |child: &mut std::process::Child| matches!(child.try_wait(), Ok(Some(_)));
    #[cfg(unix)]
    {
        let family = family(child.id());
        // SAFETY: kill only sends a signal, to the program itself or to a process it started
        // that is still the one that was found.
        unsafe {
            if !gone(child) {
                libc::kill(child.id() as libc::pid_t, libc::SIGHUP);
            }
            for &(pid, start) in &family {
                if started_at(pid) == Some(start) {
                    libc::kill(pid, libc::SIGHUP);
                }
            }
        }
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline
            && !(gone(child) && family.iter().all(|&(pid, start)| started_at(pid) != Some(start)))
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // What the program started since the first look is found again while it still runs.
        let mut left = family;
        if !gone(child) {
            left.extend(self::family(child.id()));
        }
        for (pid, start) in left {
            if started_at(pid) == Some(start) {
                // SAFETY: as above.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline && !gone(child) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !gone(child) {
            end_tree(child, false);
        }
    }
    if !gone(child) {
        let _ = child.kill();
    }
    child.wait().ok().and_then(|status| status.code())
}

// The processes a program started, and what they started, each with its start time, from
// `/proc`. Empty elsewhere.
#[cfg(unix)]
fn family(root: u32) -> Vec<(libc::pid_t, u64)> {
    let mut found = Vec::new();
    #[cfg(target_os = "linux")]
    {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return found;
        };
        let mut all: Vec<(libc::pid_t, libc::pid_t, u64)> = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<libc::pid_t>().ok()) else {
                continue;
            };
            if let Some((parent, start)) = stat(pid) {
                all.push((pid, parent, start));
            }
        }
        let mut parents = vec![root as libc::pid_t];
        while let Some(parent) = parents.pop() {
            for &(pid, of, start) in &all {
                if of == parent && !found.iter().any(|&(known, _)| known == pid) {
                    found.push((pid, start));
                    parents.push(pid);
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = root;
    found
}

// A process's parent and start time, from `/proc/PID/stat`. The name in it may hold spaces and
// brackets, so the fields are counted from the last closing bracket.
#[cfg(target_os = "linux")]
fn stat(pid: libc::pid_t) -> Option<(libc::pid_t, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &text[text.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the name: state (3), parent (4), ... start time (22).
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

#[cfg(unix)]
fn started_at(pid: libc::pid_t) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        // A process that has ended and not yet been reaped is no longer running anything.
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let state = text[text.rfind(')')? + 1..].split_whitespace().next()?;
        if state == "Z" {
            return None;
        }
        stat(pid).map(|(_, start)| start)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}
