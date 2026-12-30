//! Programs are started by their full path from PATH, never from a task's folder. Adapted in
//! behaviour from `src/program.ts` (r-spring/entomatical `development/entomatica`
//! at 1a7e7f0, GNU GPL version 3 by its LICENSE file); the code is new.
use anyhow::{bail, ensure, Context, Result};
use std::{env, ffi::{OsStr, OsString}, path::{Path, PathBuf}, process::Command};

fn is_program(path: &Path) -> bool {
    crate::util::path::is_executable_file(path)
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

#[cfg(any(windows, test))]
fn npm_shim_script_rel(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("%dp0%") || !lower.contains("node_modules") { return None; }
        for part in line.split('"') {
            let trimmed = part.trim();
            let Some(after) = trimmed.strip_prefix("%dp0%\\").or_else(|| trimmed.strip_prefix("%dp0%/")) else {
                continue;
            };
            let Some(ext) = Path::new(after).extension().and_then(OsStr::to_str) else {
                continue;
            };
            if matches!(ext.to_ascii_lowercase().as_str(), "js" | "cjs" | "mjs") && !after.contains("..") {
                return Some(after.replace('\\', "/"));
            }
        }
        None
    })
}

#[cfg(windows)]
fn resolve_npm_cmd_shim(program: &Path, args: &[String]) -> Option<(String, Vec<String>)> {
    let parent = program.parent()?;
    let content = std::fs::read_to_string(program).ok()?;
    let rel = npm_shim_script_rel(&content)?;
    let script = parent.join(&rel);
    if crate::util::path::is_symlink_or_reparse(&script) || !script.is_file() { return None; }
    let canon_parent = parent.canonicalize().ok()?;
    let canon_script = script.canonicalize().ok()?;
    if !canon_script.starts_with(&canon_parent) { return None; }
    let node_beside = parent.join("node.exe");
    let node = if is_program(&node_beside) { node_beside } else { find(OsStr::new("node")).ok()? };
    let (node_s, script_s) = (node.to_str()?.to_owned(), crate::util::path::plain_path(&canon_script).to_str()?.to_owned());
    let mut full = Vec::with_capacity(args.len() + 1);
    full.push(script_s);
    full.extend(args.iter().cloned());
    Some((node_s, full))
}

pub fn line(program: &Path, args: &[String]) -> Result<(String, Vec<String>)> {
    let text = |p: &Path| p.to_str().map(str::to_owned).with_context(|| format!("{} is not a name this command can pass on", p.display()));
    let batch = cfg!(windows) && program.extension().and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !batch { return Ok((text(program)?, args.to_vec())); }
    #[cfg(windows)]
    if let Some(resolved) = resolve_npm_cmd_shim(program, args) { return Ok(resolved); }
    let prog_s = text(program)?;
    let safe_prog = !prog_s.is_empty() && !prog_s.starts_with(['/', '-'])
        && !prog_s.contains(|c: char| c.is_control() || "\"%^&|<>!(),;=".contains(c));
    ensure!(safe_prog, "{} is a batch file whose path contains characters cmd.exe cannot pass safely. Name the program it starts, or use run", program.display());
    let plain = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control() || "\"%^&|<>!(),;=".contains(c));
    ensure!(args.iter().all(|a| plain(a)), "{} is a batch file, which cannot take these arguments safely. Name the program it starts, or use run", program.display());
    let shell = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is not set")?).join("System32").join("cmd.exe");
    ensure!(shell.is_absolute() && is_program(&shell), "cmd.exe was not found");
    let mut all = vec!["/d".into(), "/c".into(), prog_s];
    all.extend(args.iter().cloned());
    Ok((text(&shell)?, all))
}

/// From here on this process loads libraries only from Windows and its own folder. The terminal library
/// asks for `conpty.dll` by its bare name, and a session's holder runs in the project folder: one that
/// came with a checkout would run as the holder.
#[cfg(windows)]
pub(crate) fn no_planted_libraries() {
    #[link(name = "kernel32")] extern "system" { fn SetDefaultDllDirectories(flags: u32) -> i32; }
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x1000;
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS); } // SAFETY: sets a flag of this process only.
}
#[cfg(not(windows))]
pub(crate) fn no_planted_libraries() {}

pub(crate) fn windowless(command: &mut Command) -> &mut Command {
    #[cfg(windows)] { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    command
}

pub(crate) fn has_console() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")] extern "system" { fn GetConsoleWindow() -> *mut std::ffi::c_void; }
        unsafe { !GetConsoleWindow().is_null() } // SAFETY: read-only syscall returning handle.
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal() || std::io::stdout().is_terminal()
    }
}

pub(crate) fn parent_id() -> Option<u32> {
    #[cfg(unix)] { Some(std::os::unix::process::parent_id()).filter(|&p| p > 0) }
    #[cfg(not(unix))] { above(1).first().map(|(p, _)| *p) }
}

#[cfg(windows)]
pub(crate) fn windows_cmdline(pid: u32) -> Option<String> {
    use std::ffi::c_void;
    #[repr(C)]
    struct UnicodeString { length: u16, max_length: u16, buffer: *const u16 }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process: *mut c_void, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32,
        ) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = -1_073_741_820;
    const STATUS_BUFFER_TOO_SMALL: i32 = -1_073_741_789;
    const STATUS_BUFFER_OVERFLOW: i32 = -2_147_483_643;
    const MAX_CMDLINE_BYTES: usize = 65_536;
    if pid == 0 { return None; }
    // SAFETY: handle opened for limited query only and closed before returning; buffer is 8-byte aligned and bounds-checked.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() { return None; }
        let mut buf = vec![0u64; 512];
        let mut ret = 0u32;
        let mut byte_cap = buf.len() * size_of::<u64>();
        let mut status = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), byte_cap as u32, &mut ret);
        if matches!(status, STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW)
            && (ret as usize) > byte_cap && (ret as usize) <= MAX_CMDLINE_BYTES
        {
            buf.resize((ret as usize).div_ceil(size_of::<u64>()), 0);
            byte_cap = buf.len() * size_of::<u64>();
            status = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr().cast(), byte_cap as u32, &mut ret);
        }
        CloseHandle(h);
        if status != 0 || byte_cap < size_of::<UnicodeString>() { return None; }
        let us = &*(buf.as_ptr().cast::<UnicodeString>());
        if us.length == 0 || us.buffer.is_null() || us.length % 2 != 0 { return None; }
        let base = buf.as_ptr() as usize;
        let ptr = us.buffer as usize;
        let byte_len = usize::from(us.length);
        if ptr < base || !ptr.is_multiple_of(align_of::<u16>()) || ptr.checked_sub(base)?.checked_add(byte_len)? > byte_cap { return None; }
        let words = std::slice::from_raw_parts(us.buffer, byte_len / 2);
        Some(String::from_utf16_lossy(words))
    }
}

/// The folder a process is in now. Windows keeps that folder from being deleted while the process runs.
/// `None` for a process this user may not read.
#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) fn windows_cwd(pid: u32) -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn ReadProcessMemory(process: *mut c_void, from: *const c_void, to: *mut c_void, len: usize, read: *mut usize) -> i32;
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(process: *mut c_void, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
    }
    const QUERY_LIMITED_AND_READ: u32 = 0x1000 | 0x0010;
    // Offsets of 64-bit Windows: PEB.ProcessParameters, and CurrentDirectory.DosPath in what it points at.
    const PARAMETERS: usize = 0x20;
    const CURRENT_DIRECTORY: usize = 0x38;
    if pid == 0 { return None; }
    struct Open(*mut c_void);
    impl Drop for Open { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } } // SAFETY: opened below and closed once.
    // SAFETY: opens a handle that may only read; `Open` closes it.
    let process = Open(unsafe { OpenProcess(QUERY_LIMITED_AND_READ, 0, pid) });
    if process.0.is_null() { return None; }
    let read = |from: usize, to: *mut c_void, len: usize| {
        let mut got = 0usize;
        // SAFETY: `to` has room for `len` bytes at every call; an address that is not there makes the call fail.
        unsafe { ReadProcessMemory(process.0, from as *const c_void, to, len, &mut got) != 0 && got == len }
    };
    let mut basic = [0usize; 6];
    // SAFETY: PROCESS_BASIC_INFORMATION is six words, the second of them the address of the PEB.
    if unsafe { NtQueryInformationProcess(process.0, 0, basic.as_mut_ptr().cast(), size_of_val(&basic) as u32, std::ptr::null_mut()) } != 0 || basic[1] == 0 { return None; }
    let mut parameters = 0usize;
    if !read(basic[1].checked_add(PARAMETERS)?, (&raw mut parameters).cast(), size_of::<usize>()) || parameters == 0 { return None; }
    // A UNICODE_STRING: its length in bytes in the low 16 bits of the first word, then where its text is.
    let mut text = [0usize; 2];
    if !read(parameters.checked_add(CURRENT_DIRECTORY)?, text.as_mut_ptr().cast(), size_of_val(&text)) { return None; }
    let len = text[0] & 0xffff;
    if len == 0 || len % 2 != 0 || text[1] == 0 { return None; }
    let mut words = vec![0u16; len / 2];
    read(text[1], words.as_mut_ptr().cast(), len).then(|| String::from_utf16_lossy(&words))
}
#[cfg(all(windows, not(target_pointer_width = "64")))]
pub(crate) fn windows_cwd(_pid: u32) -> Option<String> { None }

pub(crate) fn process_start(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[repr(C)] #[derive(Default)] struct FileTime { low: u32, high: u32 }
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
            fn GetProcessTimes(process: *mut c_void, create: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        if pid == 0 { return None; }
        // SAFETY: limited query handle opened and closed before returning.
        unsafe {
            let h = OpenProcess(0x1000, 0, pid);
            if h.is_null() { return None; }
            let (mut code, mut create, mut exit, mut kernel, mut user) = (0u32, FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
            let alive = GetExitCodeProcess(h, &mut code) != 0 && code == 259;
            let got = alive && GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) != 0;
            CloseHandle(h);
            got.then(|| (u64::from(create.high) << 32) | u64::from(create.low))
        }
    }
    #[cfg(unix)]
    {
        libc::pid_t::try_from(pid).ok().filter(|&p| p > 0).and_then(started_at)
    }
}

/// Every process now and the one that started it.
#[cfg(windows)]
fn for_each_process(mut f: impl FnMut(u32, u32, &[u16]) -> bool) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    // SAFETY: `dwSize` is the entry's own size, and the snapshot is closed once.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE { return; }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut entry) != 0;
        while more {
            if !f(entry.th32ProcessID, entry.th32ParentProcessID, &entry.szExeFile) { break; }
            more = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
}

/// Every process now and the one that started it.
#[cfg(windows)]
pub(crate) fn everyone() -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(512);
    for_each_process(|pid, ppid, _| { out.push((pid, ppid)); true });
    out
}

/// Every process now, its parent pid, and its executable name.
#[cfg(windows)]
pub(crate) fn everyone_named() -> Vec<(u32, u32, String)> {
    let mut out = Vec::with_capacity(512);
    for_each_process(|pid, ppid, exe| { out.push((pid, ppid, String::from_utf16_lossy(&exe[..exe.iter().position(|&c| c == 0).unwrap_or(exe.len())]))); true });
    out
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
        let (me, mut all, mut direct_parent) = (std::process::id(), std::collections::HashMap::new(), None);
        for_each_process(|pid, ppid, exe| {
            if most == 1 { if pid == me { direct_parent = Some(ppid); return false; } }
            else { all.insert(pid, (ppid, String::from_utf16_lossy(&exe[..exe.iter().position(|&c| c == 0).unwrap_or(exe.len())]))); }
            true
        });
        if most == 1 { return direct_parent.filter(|&p| p > 0).map_or_else(Vec::new, |p| vec![(p, String::new())]); }
        let (mut found, mut next): (Vec<(u32, String)>, _) = (Vec::new(), all.get(&me).map(|&(p, _)| p));
        while let Some(pid) = next.filter(|&p| p > 0 && found.len() < most && !found.iter().any(|&(s, _)| s == p)) {
            let (parent, exe) = all.get(&pid).cloned().unzip();
            let runs = windows_cmdline(pid).unwrap_or_else(|| exe.unwrap_or_default());
            found.push((pid, runs));
            next = parent;
        }
        found
    }
}

#[cfg(windows)]
pub(crate) fn taskkill(pid: u32, force: bool) {
    let sys = env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("taskkill.exe"));
    if let Some(tk) = sys.filter(|p| p.is_absolute() && is_program(p)).or_else(|| find(OsStr::new("taskkill")).ok()) {
        let pid_s = pid.to_string();
        let mut cmd = Command::new(tk);
        windowless(&mut cmd).args(["/PID", &pid_s, "/T"]);
        if force { cmd.arg("/F"); }
        let _ = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    }
}

pub(crate) fn end_tree(child: &mut std::process::Child, group: bool) {
    if matches!(child.try_wait(), Ok(Some(_))) { return; }
    #[cfg(windows)]
    {
        let _ = group;
        taskkill(child.id(), true);
    }
    #[cfg(unix)]
    if group {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) { unsafe { libc::kill(-pid, libc::SIGKILL); } } // SAFETY: negative PID targets live child process group.
    }
    let _ = child.kill();
}

pub(crate) fn end_patiently(child: &mut std::process::Child, patience: std::time::Duration) -> Option<i32> {
    use std::time::{Duration, Instant};
    let gone = |c: &mut std::process::Child| matches!(c.try_wait(), Ok(Some(_)));
    let deadline = Instant::now() + patience;
    #[cfg(unix)]
    {
        let alive = |&(p, s): &(libc::pid_t, Option<u64>)| match s {
            Some(st) => started_at(p) == Some(st),
            None => unsafe { libc::kill(p, 0) == 0 }, // SAFETY: probe only.
        };
        let sig = |list: &[(libc::pid_t, Option<u64>)], s: libc::c_int| {
            for &item in list { if alive(&item) { unsafe { libc::kill(item.0, s); } } } // SAFETY: verified live PID (+ start time on Linux).
        };
        let root_pid = child.id() as libc::pid_t;
        let root_start = started_at(root_pid);
        let root_alive = || root_start.map_or_else(|| unsafe { libc::kill(root_pid, 0) == 0 }, |st| started_at(root_pid) == Some(st));
        let is_leader = unsafe { libc::getpgid(root_pid) } == root_pid;
        let group_safe = || is_leader && root_start.is_none_or(|st| started_at(root_pid).is_none_or(|actual| actual == st));
        let mut fam = family(child.id());
        if !gone(child) && root_alive() {
            // SAFETY: verified live child PID (and group only when it leads its own PGID).
            unsafe {
                if group_safe() {
                    libc::kill(-root_pid, libc::SIGTERM);
                    libc::kill(-root_pid, libc::SIGHUP);
                }
                libc::kill(root_pid, libc::SIGTERM);
                libc::kill(root_pid, libc::SIGHUP);
            }
        }
        sig(&fam, libc::SIGTERM);
        sig(&fam, libc::SIGHUP);
        while Instant::now() < deadline
            && !(gone(child)
                && fam.iter().all(|item| !alive(item))
                && !(group_safe() && unsafe { libc::kill(-root_pid, 0) == 0 }))
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Re-scan descendants of both the child (if alive) and any surviving descendants before SIGKILL.
        let mut extra = Vec::new();
        if !gone(child) && root_alive() { extra.extend(family(child.id())); }
        for &item in &fam {
            if alive(&item) {
                if let Ok(u) = u32::try_from(item.0) { extra.extend(family(u)); }
            }
        }
        for item in extra { if !fam.contains(&item) { fam.push(item); } }
        if group_safe() {
            // SAFETY: PGID still belongs to the original group even if the leader exited.
            unsafe { libc::kill(-root_pid, libc::SIGKILL); }
        }
        sig(&fam, libc::SIGKILL);
        if !gone(child) && root_alive() {
            // SAFETY: verified live child PID.
            unsafe { libc::kill(root_pid, libc::SIGKILL); }
        }
    }
    #[cfg(windows)]
    {
        let pid = child.id();
        let start = process_start(pid);
        if !patience.is_zero() && !gone(child) && (start.is_none() || process_start(pid) == start) {
            taskkill(pid, false);
        }
        while Instant::now() < deadline && !gone(child) { std::thread::sleep(Duration::from_millis(50)); }
        if !gone(child) && (start.is_none() || process_start(pid) == start) { end_tree(child, false); }
    }
    if !gone(child) { let _ = child.kill(); }
    child.wait().ok().and_then(|s| s.code())
}

#[cfg(unix)]
pub(crate) fn family(root: u32) -> Vec<(libc::pid_t, Option<u64>)> {
    let all: Vec<(libc::pid_t, libc::pid_t, Option<u64>)> = {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            let me = unsafe { libc::geteuid() };
            std::fs::read_dir("/proc").into_iter().flatten().flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
                .filter(|pid| std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == me))
                .filter_map(|pid| stat(pid).filter(|&(dead, _, _)| !dead).map(|(_, ppid, start)| (pid, ppid, Some(start)))).collect()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Command::new("ps").args(["-eo", "pid=,ppid="]).output().ok().filter(|o| o.status.success()).map(|out| {
                String::from_utf8_lossy(&out.stdout).lines().filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, None))
                }).collect()
            }).unwrap_or_default()
        }
    };
    let (mut found, mut stack) = (Vec::new(), vec![root as libc::pid_t]);
    while let Some(parent) = stack.pop() {
        for &(pid, of, start) in &all {
            if of == parent && !found.iter().any(|&(k, _)| k == pid) { found.push((pid, start)); stack.push(pid); }
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn stat(pid: libc::pid_t) -> Option<(bool, libc::pid_t, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = text.rsplit_once(')')?.1.split_whitespace();
    let dead = matches!(f.next()?, "Z" | "X");
    Some((dead, f.next()?.parse().ok()?, f.nth(17)?.parse().ok()?))
}

#[cfg(unix)]
pub(crate) fn started_at(pid: libc::pid_t) -> Option<u64> {
    #[cfg(target_os = "linux")] { stat(pid).filter(|&(z, _, _)| !z).map(|(_, _, s)| s) }
    #[cfg(not(target_os = "linux"))] { let _ = pid; None }
}

#[cfg(test)]
mod tests {
    #[cfg(any(windows, target_os = "linux"))]
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "run by the test below, in a folder of its own"]
    fn loads_what_lies_in_its_folder() {
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
            fn FreeLibrary(module: *mut std::ffi::c_void) -> i32;
        }
        let name: Vec<u16> = "ento-planted.dll\0".encode_utf16().collect();
        // SAFETY: a copy of Windows' own version.dll, loaded and let go.
        unsafe {
            let before = LoadLibraryW(name.as_ptr());
            assert!(!before.is_null(), "Windows no longer looks in the folder a program runs in");
            FreeLibrary(before);
            no_planted_libraries();
            assert!(LoadLibraryW(name.as_ptr()).is_null(), "it was loaded from the project folder");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_library_in_the_project_folder_is_not_loaded() {
        let folder = tempfile::tempdir().unwrap();
        let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
        std::fs::copy(system.join("version.dll"), folder.path().join("ento-planted.dll")).unwrap();
        let mut command = Command::new(env::current_exe().unwrap());
        command.args(["program::tests::loads_what_lies_in_its_folder", "--exact", "--ignored"]).current_dir(folder.path());
        let out = windowless(&mut command).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_program_exec_and_zombie_checks() {
        use std::os::unix::fs::PermissionsExt;
        // Put executable probe next to test binary so noexec /tmp cannot interfere.
        let base = env::current_exe().unwrap().parent().unwrap().join(format!("ento-prog-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let non_exec = base.join("plain");
        let exec = base.join("run");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_program(&non_exec));
        let _ = std::fs::remove_dir_all(&base);

        // A short-lived exited child becomes a zombie until waited.
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if stat(pid).is_some_and(|(dead, _, _)| dead) { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(started_at(pid).is_none());
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_end_patiently_stops_sighup_ignoring_child() {
        let mut child = Command::new("/bin/sh").args(["-c", "trap '' HUP; sleep 30"]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let start = std::time::Instant::now();
        let _ = end_patiently(&mut child, std::time::Duration::from_secs(2));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn npm_shim_script_rel_extracts_quoted_entry_and_rejects_traversal() {
        let std_npm = "@ECHO off\r\nSETLOCAL\r\nSET \"dp0=%~dp0\"\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";
        assert_eq!(npm_shim_script_rel(std_npm).as_deref(), Some("node_modules/@openai/codex/bin/codex.js"));
        let explicit_node = "@ECHO off\r\nSET \"dp0=%~dp0\"\r\n\"C:\\Program Files\\nodejs\\node.exe\" \"%dp0%\\node_modules\\stand-in\\codex.js\" %*\r\n";
        assert_eq!(npm_shim_script_rel(explicit_node).as_deref(), Some("node_modules/stand-in/codex.js"));
        let traversal = "\"node\" \"%dp0%\\node_modules\\..\\evil.js\" %*\r\n";
        assert_eq!(npm_shim_script_rel(traversal), None);
    }
}
