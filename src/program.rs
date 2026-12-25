//! Programs are started by their full path from PATH, never from a task's folder. Adapted in
//! behaviour from `src/program.ts` (r-spring/entomatical `development/entomatica`
//! at 1a7e7f0, GNU GPL version 3 by its LICENSE file); the code is new.
use anyhow::{bail, ensure, Context, Result};
use std::{env, ffi::{OsStr, OsString}, path::{Path, PathBuf}, process::Command};

fn is_program(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; meta.is_file() && meta.permissions().mode() & 0o111 != 0 }
    #[cfg(not(unix))] { meta.is_file() }
}

fn endings(name: &Path) -> Vec<OsString> {
    if cfg!(windows) && name.extension().is_none() {
        let listed = env::var_os("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        return listed.to_string_lossy().split(';').filter(|e| e.starts_with('.') && e.len() > 1)
            .map(|e| OsString::from(e.to_ascii_lowercase())).collect();
    }
    vec![OsString::new()]
}

pub fn find(name: &OsStr) -> Result<PathBuf> {
    ensure!(!name.is_empty(), "Specify a program");
    let given = Path::new(name);
    if given.components().count() > 1 || given.is_absolute() {
        let full = env::current_dir()?.join(given);
        ensure!(is_program(&full), "{} is not a program", full.display());
        return Ok(full);
    }
    let endings = endings(given);
    for folder in env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|f| f.is_absolute()) {
        for ending in &endings {
            let mut file = name.to_os_string(); file.push(ending);
            let full = folder.join(file);
            if is_program(&full) { return Ok(full); }
        }
    }
    bail!("{} was not found on PATH. Install it or give its full path", given.display())
}

pub fn line(program: &Path, args: &[String]) -> Result<(String, Vec<String>)> {
    let text = |p: &Path| p.to_str().map(str::to_owned).with_context(|| format!("{} is not a name this command can pass on", p.display()));
    let batch = cfg!(windows) && program.extension().and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !batch { return Ok((text(program)?, args.to_vec())); }
    let plain = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || "\"%^&|<>!()".contains(c));
    ensure!(args.iter().all(|a| plain(a)), "{} is a batch file, which cannot take these arguments safely. Name the program it starts, or use run", program.display());
    let shell = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is not set")?).join("System32").join("cmd.exe");
    ensure!(shell.is_absolute() && is_program(&shell), "cmd.exe was not found");
    let mut all = vec!["/d".into(), "/c".into(), text(program)?];
    all.extend(args.iter().cloned());
    Ok((text(&shell)?, all))
}

pub(crate) fn windowless(command: &mut Command) -> &mut Command {
    #[cfg(windows)] { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    command
}

#[cfg_attr(unix, allow(dead_code))]
pub(crate) fn has_console() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")] extern "system" { fn GetConsoleWindow() -> *mut std::ffi::c_void; }
        unsafe { !GetConsoleWindow().is_null() } // SAFETY: read-only syscall returning handle.
    }
    #[cfg(not(windows))] { true }
}

pub(crate) fn parent_id() -> Option<u32> {
    #[cfg(unix)] { Some(std::os::unix::process::parent_id()).filter(|&p| p > 0) }
    #[cfg(not(unix))] { above(1).first().map(|(p, _)| *p) }
}

pub(crate) fn above(most: usize) -> Vec<(u32, String)> {
    if most == 0 { return Vec::new(); }
    #[cfg(unix)]
    {
        let (mut found, mut next): (Vec<(u32, String)>, _) = (Vec::new(), Some(std::os::unix::process::parent_id()));
        while let Some(pid) = next.filter(|&p| p > 0 && found.len() < most && !found.iter().any(|&(s, _)| s == p)) {
            let runs = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            found.push((pid, String::from_utf8_lossy(&runs).replace('\0', " ")));
            #[cfg(target_os = "linux")] { next = stat(pid as libc::pid_t).and_then(|(_, ppid, _)| u32::try_from(ppid).ok()); }
            #[cfg(not(target_os = "linux"))] { next = None; }
        }
        found
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[repr(C)]
        struct Entry { size: u32, usage: u32, process: u32, heap: usize, module: u32, threads: u32, parent: u32, priority: i32, flags: u32, exe: [u16; 260] }
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> *mut c_void;
            fn Process32FirstW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
            fn Process32NextW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        let (me, mut all, mut direct_parent) = (std::process::id(), std::collections::HashMap::new(), None);
        // SAFETY: `entry.size` matches `Entry`, and `snap` is closed once before returning.
        unsafe {
            let snap = CreateToolhelp32Snapshot(0x2, 0);
            if snap.is_null() || snap as isize == -1 { return Vec::new(); }
            let mut entry: Entry = std::mem::zeroed();
            entry.size = size_of::<Entry>() as u32;
            let mut more = Process32FirstW(snap, &mut entry) != 0;
            while more {
                if most == 1 {
                    if entry.process == me { direct_parent = Some(entry.parent); break; }
                } else {
                    let end = entry.exe.iter().position(|&c| c == 0).unwrap_or(entry.exe.len());
                    all.insert(entry.process, (entry.parent, String::from_utf16_lossy(&entry.exe[..end])));
                }
                more = Process32NextW(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
        }
        if most == 1 { return direct_parent.filter(|&p| p > 0).map_or_else(Vec::new, |p| vec![(p, String::new())]); }
        let (mut found, mut next): (Vec<(u32, String)>, _) = (Vec::new(), all.get(&me).map(|&(p, _)| p));
        while let Some(pid) = next.filter(|&p| p > 0 && found.len() < most && !found.iter().any(|&(s, _)| s == p)) {
            let (parent, runs) = all.get(&pid).cloned().unzip();
            found.push((pid, runs.unwrap_or_default()));
            next = parent;
        }
        found
    }
}

pub(crate) fn end_tree(child: &mut std::process::Child, group: bool) {
    #[cfg(windows)]
    {
        let _ = group;
        let sys = env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("taskkill.exe"));
        if let Some(tk) = sys.filter(|p| p.is_absolute() && is_program(p)).or_else(|| find(OsStr::new("taskkill")).ok()) {
            let _ = windowless(&mut Command::new(tk)).args(["/PID", &child.id().to_string(), "/T", "/F"])
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
    }
    #[cfg(unix)]
    if group {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) { unsafe { libc::kill(-pid, libc::SIGKILL); } } // SAFETY: negative PID targets process group.
    }
    let _ = child.kill();
}

pub(crate) fn end_patiently(child: &mut std::process::Child, patience: std::time::Duration) -> Option<i32> {
    use std::time::{Duration, Instant};
    let gone = |c: &mut std::process::Child| matches!(c.try_wait(), Ok(Some(_)));
    let deadline = Instant::now() + patience;
    #[cfg(unix)]
    {
        let sig = |list: &[(libc::pid_t, u64)], s: libc::c_int| {
            for &(pid, start) in list { if started_at(pid) == Some(start) { unsafe { libc::kill(pid, s); } } } // SAFETY: verified live PID + start time.
        };
        let mut fam = family(child.id());
        if !gone(child) { unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGHUP); } } // SAFETY: live child PID.
        sig(&fam, libc::SIGHUP);
        while Instant::now() < deadline && !(gone(child) && fam.iter().all(|&(p, s)| started_at(p) != Some(s))) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !gone(child) { fam.extend(family(child.id())); }
        sig(&fam, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        while Instant::now() < deadline && !gone(child) { std::thread::sleep(Duration::from_millis(50)); }
        if !gone(child) { end_tree(child, false); }
    }
    if !gone(child) { let _ = child.kill(); }
    child.wait().ok().and_then(|s| s.code())
}

#[cfg(unix)]
fn family(root: u32) -> Vec<(libc::pid_t, u64)> {
    let mut found = Vec::new();
    #[cfg(target_os = "linux")]
    if let Ok(entries) = std::fs::read_dir("/proc") {
        let all: Vec<_> = entries.flatten().filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
            .filter_map(|pid| stat(pid).map(|(_, ppid, start)| (pid, ppid, start))).collect();
        let mut stack = vec![root as libc::pid_t];
        while let Some(parent) = stack.pop() {
            for &(pid, of, start) in &all {
                if of == parent && !found.iter().any(|&(k, _)| k == pid) { found.push((pid, start)); stack.push(pid); }
            }
        }
    }
    #[cfg(not(target_os = "linux"))] let _ = root;
    found
}

#[cfg(target_os = "linux")]
fn stat(pid: libc::pid_t) -> Option<(bool, libc::pid_t, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = text[text.rfind(')')? + 1..].split_whitespace();
    Some((f.next()? == "Z", f.next()?.parse().ok()?, f.nth(17)?.parse().ok()?))
}

#[cfg(unix)]
fn started_at(pid: libc::pid_t) -> Option<u64> {
    #[cfg(target_os = "linux")] { stat(pid).filter(|&(z, _, _)| !z).map(|(_, _, s)| s) }
    #[cfg(not(target_os = "linux"))] { let _ = pid; None }
}
