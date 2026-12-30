//! Managed process supervisor for `bundle` and `hybrid` v2 add-ons.
//!
//! Stores per-add-on runtime metadata under `~/.entomatica/addons/runtime/<id>.json` and
//! provides `DaemonSupervisor` so the long-lived `entomatica addons bus` daemon supervises
//! child processes with crash-recovery backoff (3 restarts in 60s -> `faulted`).

use super::bus;
use super::manifest::{self, Manifest, Mode};
use super::registry::{self, Entry};
use crate::home;
use crate::program;
use crate::util::{fsx, path, proc as uproc, time};
use crate::vault::redact_display;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const STDERR_RING_LINES: usize = 64;
const STOP_GRACE: Duration = Duration::from_secs(2);
const RESTART_WINDOW_SECS: u64 = 60;
const MAX_RESTARTS_IN_WINDOW: usize = 3;

static RUNTIME_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default)]
pub(crate) struct LiveAddonMetrics {
    pub(crate) connected: bool,
    pub(crate) supervised: bool,
    pub(crate) lag: usize,
    pub(crate) accepted: u64,
    pub(crate) dropped: u64,
    pub(crate) web_url: Option<String>,
    pub(crate) last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RuntimeState {
    addon_id: String,
    version: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    pgid: Option<u32>,
    #[serde(default)]
    process_start: Option<u64>,
    #[serde(default)]
    started_at: u64,
    #[serde(default)]
    state: String,
    #[serde(default)]
    restarts: Vec<u64>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    stderr_tail: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web_url: Option<String>,
}

pub(crate) const fn platform_target() -> Option<&'static str> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        Some("windows-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("linux-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some("linux-arm64")
    }
    #[cfg(not(any(
        all(windows, target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        None
    }
}

fn runtime_dir() -> Result<PathBuf> {
    let dir = registry::addons_dir()?.join("runtime");
    path::ensure_private_dir(&dir)?;
    Ok(dir)
}

fn runtime_file(id: &str) -> Result<PathBuf> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    Ok(runtime_dir()?.join(format!("{id}.json")))
}

fn stderr_log_file(id: &str) -> Result<PathBuf> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    Ok(runtime_dir()?.join(format!("{id}.stderr.log")))
}

pub(crate) fn remove_runtime_logs(id: &str) -> Result<()> {
    let f = stderr_log_file(id)?;
    if !path::is_symlink_or_reparse(&f) {
        let _ = fsx::remove_if_exists(&f);
    }
    Ok(())
}

pub(crate) fn remove_runtime_state(id: &str) -> Result<()> {
    remove_runtime_logs(id)?;
    let f = runtime_file(id)?;
    if !path::is_symlink_or_reparse(&f) {
        let _ = fsx::remove_if_exists(&f);
    }
    Ok(())
}

fn read_stderr_tail(id: &str) -> Vec<String> {
    let Ok(f) = stderr_log_file(id) else {
        return Vec::new();
    };
    if path::is_symlink_or_reparse(&f) {
        return Vec::new();
    }
    let mut lines = fsx::read_tail_lines(&f, 65_536).unwrap_or_default();
    if lines.len() > STDERR_RING_LINES {
        lines = lines.split_off(lines.len() - STDERR_RING_LINES);
    }
    lines.into_iter().map(|l| redact_display(&l)).collect()
}

fn read_runtime(id: &str) -> Result<RuntimeState> {
    let f = runtime_file(id)?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to read symlinked runtime metadata");
    let mut st: RuntimeState = fsx::read_json_or_default(&f)?;
    if st.addon_id.is_empty() {
        st.addon_id = id.to_owned();
    }
    Ok(st)
}

fn write_runtime(st: &RuntimeState) -> Result<()> {
    let f = runtime_file(&st.addon_id)?;
    ensure!(!path::is_symlink_or_reparse(&f), "Refusing to overwrite symlinked runtime metadata");
    fsx::write_json_atomic_private(&f, st, true)
}

pub(crate) fn set_web_url(id: &str, web_url: Option<&str>) {
    if !manifest::valid_id(id) {
        return;
    }
    let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut st) = read_runtime(id) {
        st.web_url = web_url.map(str::to_owned);
        let _ = write_runtime(&st);
    }
}

fn build_addon_command(entry: &Entry, manifest: &Manifest, root: &std::path::Path) -> Result<Command> {
    if let Some(target) = platform_target() {
        if let Some(rel) = manifest.entry.get(target) {
            ensure!(manifest::valid_rel_path(rel), "Invalid executable path in manifest");
            let bin = path::plain_path(&root.join(rel));
            ensure!(!path::is_symlink_or_reparse(&bin), "Refusing to execute symlinked add-on binary");
            ensure!(
                path::path_inside(&bin, root),
                "Add-on executable escapes installed bundle directory"
            );
            ensure!(bin.is_file(), "Add-on executable is missing: {rel}");
            #[cfg(unix)]
            if !path::is_executable_file(&bin) {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&bin, fs::Permissions::from_mode(0o700));
                ensure!(
                    path::is_executable_file(&bin),
                    "Add-on executable {rel} is not runnable (check permissions or noexec mount)"
                );
            }
            return Ok(Command::new(bin));
        }
    }

    if let Some(rel) = manifest.entry.get("node") {
        ensure!(manifest::valid_rel_path(rel), "Invalid node entry path in manifest");
        let script = path::plain_path(&root.join(rel));
        ensure!(!path::is_symlink_or_reparse(&script), "Refusing to execute symlinked add-on script");
        ensure!(
            path::path_inside(&script, root),
            "Add-on node entry escapes add-on directory"
        );
        ensure!(script.is_file(), "Add-on node entry is missing: {rel}");
        let node_bin = program::find(std::ffi::OsStr::new("node"))
            .context("Node.js ('node') is required to run this add-on but was not found on PATH")?;
        let mut cmd = Command::new(path::plain_path(&node_bin));
        cmd.arg(&script);
        return Ok(cmd);
    }

    let target_label = platform_target().unwrap_or("this platform");
    bail!(
        "Add-on {} does not declare an executable for {target_label} or a cross-platform 'node' entry",
        entry.id
    )
}

enum SpawnOutcome {
    Companion(Value),
    AlreadyRunning(Value),
    Spawned {
        child: Child,
        pid: u32,
        pgid: Option<u32>,
        process_start: Option<u64>,
        reply: Value,
    },
}

fn spawn_detached(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::{io::AsRawHandle, process::CommandExt};
        const DETACHED_FLAGS: u32 = 0x0800_0000 | 0x200; // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        const BREAKAWAY: u32 = 0x0100_0000; // CREATE_BREAKAWAY_FROM_JOB
        #[link(name = "kernel32")]
        extern "system" {
            fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
        }
        for h in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            // SAFETY: this process's own standard handles; missing/invalid handles are ignored by Win32.
            unsafe {
                SetHandleInformation(h.cast(), 1, 0);
            }
        }
        cmd.creation_flags(DETACHED_FLAGS | BREAKAWAY);
        cmd.spawn().or_else(|e| {
            // Access denied when the parent job forbids breakaway; retry without BREAKAWAY.
            if e.raw_os_error() == Some(5) {
                cmd.creation_flags(DETACHED_FLAGS).spawn()
            } else {
                Err(e)
            }
        })
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
    }
}

fn spawn_addon_process(id: &str, bus_running: bool) -> Result<SpawnOutcome> {
    let (entry, manifest, grant) = registry::load_installed(id)?;
    ensure!(
        entry.enabled && grant.enabled,
        "Add-on {id} is not enabled. Review its permissions and run  entomatica addons enable {id}"
    );

    let bus_path = bus::bus_file()?;

    if manifest.mode == Mode::Companion {
        return Ok(SpawnOutcome::Companion(json!({
            "id": id,
            "mode": "companion",
            "state": "external",
            "bus_running": bus_running,
            "note": "Companion add-ons are launched externally and connect to the Entomatica Add-on Bus."
        })));
    }

    let mut st = read_runtime(id)?;
    if let Some(pid) = st.pid {
        if is_pid_alive(pid, st.process_start) {
            return Ok(SpawnOutcome::AlreadyRunning(json!({
                "id": id,
                "version": entry.version,
                "state": "running",
                "pid": pid,
                "already_running": true,
                "bus_running": bus_running
            })));
        }
    }

    let now = time::now_u64();
    st.restarts
        .retain(|&t| now.saturating_sub(t) <= RESTART_WINDOW_SECS);
    if st.restarts.len() >= MAX_RESTARTS_IN_WINDOW {
        st.state = "faulted".to_owned();
        st.last_error = Some("Exceeded 3 restarts in 60 seconds".to_owned());
        st.pid = None;
        st.pgid = None;
        st.process_start = None;
        st.web_url = None;
        write_runtime(&st)?;
        bail!("Add-on {id} faulted after 3 restarts in 60 seconds");
    }

    let root = path::plain_path(
        &registry::installed_root(&entry)
            .with_context(|| format!("Add-on {id} has no installed bundle directory"))?,
    );
    let mut cmd = build_addon_command(&entry, &manifest, &root)?;

    let data_dir = path::plain_path(&home::addons_data_dir(id)?);
    let bus_path = bus_path
        .parent()
        .map(|p| path::plain_path(p).join(bus_path.file_name().unwrap_or_default()))
        .unwrap_or_else(|| path::plain_path(&bus_path));
    ensure!(
        !path::is_symlink_or_reparse(&data_dir),
        "Refusing to use symlinked add-on data directory"
    );
    let err_log = stderr_log_file(id)?;
    ensure!(
        !path::is_symlink_or_reparse(&err_log),
        "Refusing to write symlinked add-on stderr log"
    );
    let err_file = fsx::open_private_options()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&err_log)
        .with_context(|| format!("opening {}", err_log.display()))?;

    uproc::windowless(&mut cmd)
        .current_dir(&data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .env("ENTOMATICA_ADDON_BUS", bus_path.as_os_str())
        .env("ENTOMATICA_ADDON_ID", id)
        .env("ENTOMATICA_ADDON_DATA_DIR", data_dir.as_os_str())
        .env("ENTOMATICA_ADDON_DIR", root.as_os_str());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid()/setpgid() are async-signal-safe and isolate managed add-ons
        // into their own session and process group so terminal signals do not kill them
        // and stop() can reliably signal the entire descendant tree.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    let _ = libc::setpgid(0, 0);
                }
                Ok(())
            });
        }
    }

    let child = spawn_detached(&mut cmd)
        .with_context(|| format!("starting managed add-on {id}"))?;
    let pid = child.id();
    let p_start = program::process_start(pid);
    #[cfg(unix)]
    let pgid = Some(pid);
    #[cfg(not(unix))]
    let pgid = None;

    st.addon_id = id.to_owned();
    st.version = entry.version.clone();
    st.pid = Some(pid);
    st.pgid = pgid;
    st.process_start = p_start;
    st.started_at = now;
    st.state = "running".to_owned();
    st.restarts.push(now);
    st.last_error = None;
    st.stderr_tail.clear();
    st.web_url = None;
    write_runtime(&st)?;

    Ok(SpawnOutcome::Spawned {
        child,
        pid,
        pgid,
        process_start: p_start,
        reply: json!({
            "id": id,
            "version": entry.version,
            "state": "running",
            "pid": pid,
            "bus_running": bus_running
        }),
    })
}

struct ManagedAddon {
    child: Option<Child>,
    pid: Option<u32>,
    pgid: Option<u32>,
    process_start: Option<u64>,
    manual_stop: bool,
    backoff_secs: u64,
    next_restart_at: Option<Instant>,
}

/// Long-lived supervisor owned by `entomatica addons bus`.
/// Tracks child handles, reaps exited processes, and performs crash-recovery backoff
/// (max 3 restarts in 60s -> `faulted`).
#[derive(Default)]
pub(crate) struct DaemonSupervisor {
    managed: Mutex<HashMap<String, ManagedAddon>>,
}

impl DaemonSupervisor {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn start_addon(&self, id: &str) -> Result<Value> {
        ensure!(manifest::valid_id(id), "Invalid add-on ID");
        // Check if already supervised and alive.
        {
            let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = map.get_mut(id) {
                if let Some(ref mut child) = m.child {
                    if matches!(child.try_wait(), Ok(None)) {
                        return Ok(json!({
                            "id": id,
                            "state": "running",
                            "pid": m.pid,
                            "already_running": true,
                            "bus_running": true
                        }));
                    }
                }
                m.manual_stop = false;
                m.next_restart_at = None;
            }
        }

        match spawn_addon_process(id, true)? {
            SpawnOutcome::Companion(v) | SpawnOutcome::AlreadyRunning(v) => Ok(v),
            SpawnOutcome::Spawned {
                child,
                pid,
                pgid,
                process_start,
                reply,
            } => {
                let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
                map.insert(
                    id.to_owned(),
                    ManagedAddon {
                        child: Some(child),
                        pid: Some(pid),
                        pgid,
                        process_start,
                        manual_stop: false,
                        backoff_secs: 1,
                        next_restart_at: None,
                    },
                );
                Ok(reply)
            }
        }
    }

    pub(crate) fn stop_addon(&self, id: &str) -> Result<Value> {
        ensure!(manifest::valid_id(id), "Invalid add-on ID");
        let child = {
            let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = map.get_mut(id) {
                m.manual_stop = true;
                m.next_restart_at = None;
                m.child.take()
            } else {
                None
            }
        };
        let mut res = stop(id)?;
        if let Some(mut child) = child {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
            res["was_running"] = json!(true);
        }
        {
            let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(id);
        }
        Ok(res)
    }

    pub(crate) fn auto_start_enabled(&self) -> Vec<String> {
        let mut started = Vec::new();
        if let Ok(ids) = registry::auto_start_ids() {
            for id in ids {
                if self.start_addon(&id).is_ok() {
                    started.push(id);
                }
            }
        }
        started
    }

    /// Non-blocking supervision tick: detects exited children, schedules exponential-backoff
    /// crash restarts (up to 3 in 60s), and returns IDs whose runtime state changed.
    pub(crate) fn tick(&self) -> Vec<String> {
        let mut changed = Vec::new();
        let mut due_restarts: Vec<(String, u64)> = Vec::new();
        let now_inst = Instant::now();

        {
            let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            for (id, m) in map.iter_mut() {
                if m.manual_stop {
                    continue;
                }
                if let Some(ref mut child) = m.child {
                    match child.try_wait() {
                        Ok(None) => continue,
                        Ok(Some(status)) => {
                            m.child = None;
                            m.pid = None;
                            m.pgid = None;
                            m.process_start = None;
                            let tail = read_stderr_tail(id);
                            let now = time::now_u64();
                            let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                            if let Ok(mut st) = read_runtime(id) {
                                st.pid = None;
                                st.pgid = None;
                                st.process_start = None;
                                st.web_url = None;
                                st.stderr_tail = tail.clone();
                                if status.success() {
                                    st.state = "stopped".to_owned();
                                    st.last_error = None;
                                    m.next_restart_at = None;
                                } else {
                                    st.restarts.retain(|&t| now.saturating_sub(t) <= RESTART_WINDOW_SECS);
                                    let detail = tail
                                        .iter()
                                        .rev()
                                        .find(|l| !l.trim().is_empty())
                                        .map(|l| format!("Exited with status {status}: {}", l.trim()))
                                        .unwrap_or_else(|| format!("Exited with status {status}"));
                                    let auto_restart = registry::load_installed(id)
                                        .is_ok_and(|(e, _, g)| e.enabled && g.enabled && e.auto_start);
                                    if auto_restart && st.restarts.len() < MAX_RESTARTS_IN_WINDOW {
                                        st.state = "restarting".to_owned();
                                        st.last_error = Some(detail);
                                        let delay = m.backoff_secs.clamp(1, 8);
                                        m.next_restart_at = Some(now_inst + Duration::from_secs(delay));
                                        m.backoff_secs = (delay * 2).min(8);
                                    } else if auto_restart {
                                        st.state = "faulted".to_owned();
                                        st.last_error = Some(format!("Exceeded 3 restarts in 60 seconds ({detail})"));
                                        m.next_restart_at = None;
                                    } else {
                                        st.state = "faulted".to_owned();
                                        st.last_error = Some(detail);
                                        m.next_restart_at = None;
                                    }
                                }
                                let _ = write_runtime(&st);
                            }
                            changed.push(id.clone());
                        }
                        Err(_) => {}
                    }
                } else if let Some(when) = m.next_restart_at {
                    if now_inst >= when {
                        m.next_restart_at = None;
                        due_restarts.push((id.clone(), m.backoff_secs));
                    }
                }
            }
        }

        for (id, next_backoff) in due_restarts {
            // Re-verify still enabled before restarting.
            let still_enabled = registry::load_installed(&id)
                .is_ok_and(|(e, _, g)| e.enabled && g.enabled);
            if !still_enabled {
                continue;
            }
            match spawn_addon_process(&id, true) {
                Ok(SpawnOutcome::Spawned {
                    child,
                    pid,
                    pgid,
                    process_start,
                    ..
                }) => {
                    let mut map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
                    map.insert(
                        id.clone(),
                        ManagedAddon {
                            child: Some(child),
                            pid: Some(pid),
                            pgid,
                            process_start,
                            manual_stop: false,
                            backoff_secs: next_backoff,
                            next_restart_at: None,
                        },
                    );
                    changed.push(id);
                }
                Ok(_) => {}
                Err(err) => {
                    let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    if let Ok(mut st) = read_runtime(&id) {
                        st.state = "faulted".to_owned();
                        st.last_error = Some(err.to_string());
                        st.pid = None;
                        st.pgid = None;
                        st.process_start = None;
                        st.web_url = None;
                        let _ = write_runtime(&st);
                    }
                    changed.push(id);
                }
            }
        }

        changed
    }

    pub(crate) fn supervised_ids(&self) -> Vec<String> {
        let map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, m)| !m.manual_stop && (m.child.is_some() || m.next_restart_at.is_some()))
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub(crate) fn stop_all(&self) {
        let ids: Vec<String> = {
            let map = self.managed.lock().unwrap_or_else(|e| e.into_inner());
            map.keys().cloned().collect()
        };
        for id in ids {
            let _ = self.stop_addon(&id);
        }
    }
}

/// Ensures `entomatica addons bus` is running, spawning a detached daemon when offline.
pub(crate) fn ensure_bus_running() -> Result<bool> {
    if bus::read_bus_file()?.is_some() {
        return Ok(true);
    }
    #[cfg(test)]
    {
        // Never spawn the `cargo test` binary as an `addons bus` daemon inside unit tests.
        Ok(false)
    }
    #[cfg(not(test))]
    {
        let exe = path::plain_path(&std::env::current_exe().context("locating entomatica executable")?);
        let mut cmd = Command::new(exe);
        cmd.args(["addons", "bus"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        uproc::windowless(&mut cmd);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid() detaches the bus daemon from the CLI session cleanly.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        let _ = libc::setpgid(0, 0);
                    }
                    Ok(())
                });
            }
        }
        let _child = spawn_detached(&mut cmd).context("starting entomatica addons bus daemon")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if bus::read_bus_file()?.is_some() {
                return Ok(true);
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(bus::read_bus_file()?.is_some())
    }
}

pub(crate) fn start_managed(id: &str) -> Result<Value> {
    let bus_up = ensure_bus_running().unwrap_or(false);
    if bus_up {
        if let Ok(Some(res)) = bus::control_start_addon(id) {
            return Ok(res);
        }
    }
    start(id)
}

pub(crate) fn stop_managed(id: &str) -> Result<Value> {
    if bus::read_bus_file()?.is_some() {
        if let Ok(Some(res)) = bus::control_stop_addon(id) {
            return Ok(res);
        }
    }
    stop(id)
}

fn is_pid_alive(pid: u32, expected_start: Option<u64>) -> bool {
    if pid <= 1 {
        return false;
    }
    if let Some(want) = expected_start {
        return program::process_start(pid) == Some(want);
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        program::process_start(pid).is_some()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Ok(p) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only probes whether the PID exists.
        unsafe { libc::kill(p, 0) == 0 }
    }
}

#[cfg(target_os = "linux")]
fn pgid_live_members(pgid: u32) -> Vec<libc::pid_t> {
    let Ok(target_pgid) = libc::pid_t::try_from(pgid) else {
        return Vec::new();
    };
    if target_pgid <= 1 {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<libc::pid_t>().ok())
            .filter(|&p| p > 1)
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let Some(state) = fields.next() else {
            continue;
        };
        if matches!(state, "Z" | "X") {
            continue;
        }
        let _ppid = fields.next();
        if fields.next().and_then(|v| v.parse::<libc::pid_t>().ok()) == Some(target_pgid) {
            found.push(pid);
        }
    }
    found
}

#[cfg(unix)]
fn pgid_safe_to_signal(pgid: u32, expected_start: Option<u64>) -> bool {
    if pgid <= 1 {
        return false;
    }
    // If a leader PID is still present under `pgid`, make sure it was not recycled by an unrelated process.
    if let (Some(want), Some(actual)) = (expected_start, program::process_start(pgid)) {
        if actual != want {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn pgid_has_live_members(pgid: Option<u32>, expected_start: Option<u64>) -> bool {
    let Some(g) = pgid.filter(|&g| pgid_safe_to_signal(g, expected_start)) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    {
        !pgid_live_members(g).is_empty()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(p) = libc::pid_t::try_from(g) else {
            return false;
        };
        // SAFETY: signal 0 probes process-group existence without delivering a signal.
        unsafe { libc::kill(-p, 0) == 0 }
    }
}

fn is_group_or_pid_alive(pid: u32, pgid: Option<u32>, expected_start: Option<u64>) -> bool {
    if is_pid_alive(pid, expected_start) {
        return true;
    }
    #[cfg(unix)]
    {
        pgid_has_live_members(pgid, expected_start)
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
        false
    }
}

fn signal_pid(pid: u32, pgid: Option<u32>, expected_start: Option<u64>, force: bool) {
    if pid <= 1 {
        return;
    }
    #[cfg(unix)]
    {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        let desc = program::family(pid);
        if let Some(g) = pgid.filter(|&g| pgid_safe_to_signal(g, expected_start)) {
            if let Ok(gp) = libc::pid_t::try_from(g) {
                // SAFETY: managed add-ons start in their own session/process group via setsid()/setpgid(0, 0),
                // and `pgid_safe_to_signal` verifies the leader PID has not been recycled.
                unsafe {
                    libc::kill(-gp, sig);
                }
            }
        }
        if is_pid_alive(pid, expected_start) {
            if let Ok(p) = libc::pid_t::try_from(pid) {
                // SAFETY: caller verified the PID matched its recorded start time.
                unsafe {
                    libc::kill(p, sig);
                }
            }
        }
        for &(dp, st) in &desc {
            if dp > 1 && program::started_at(dp) == st {
                // SAFETY: verified descendant PID matching its recorded start time.
                unsafe {
                    libc::kill(dp, sig);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = pgid;
        if is_pid_alive(pid, expected_start) {
            program::taskkill(pid, force);
        }
    }
}

pub(crate) fn start(id: &str) -> Result<Value> {
    let bus_running = bus::read_bus_file()?.is_some();
    match spawn_addon_process(id, bus_running)? {
        SpawnOutcome::Companion(v) | SpawnOutcome::AlreadyRunning(v) => Ok(v),
        SpawnOutcome::Spawned {
            mut child,
            pid,
            process_start: p_start,
            reply,
            ..
        } => {
            let id_owned = id.to_owned();
            thread::spawn(move || {
                let status = child.wait();
                let tail = read_stderr_tail(&id_owned);
                let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(mut cur) = read_runtime(&id_owned) {
                    if cur.pid == Some(pid) && cur.process_start == p_start && cur.state == "running" {
                        cur.pid = None;
                        cur.pgid = None;
                        cur.process_start = None;
                        cur.web_url = None;
                        cur.stderr_tail = tail;
                        match status {
                            Ok(s) if s.success() => {
                                cur.state = "stopped".to_owned();
                                cur.last_error = None;
                            }
                            Ok(s) => {
                                cur.state = "faulted".to_owned();
                                cur.last_error = Some(format!("Exited with status {s}"));
                            }
                            Err(e) => {
                                cur.state = "faulted".to_owned();
                                cur.last_error = Some(e.to_string());
                            }
                        }
                        let _ = write_runtime(&cur);
                    }
                }
            });
            Ok(reply)
        }
    }
}

pub(crate) fn stop(id: &str) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let mut was_running = false;
    let mut forced = false;

    let target = {
        let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = read_runtime(id)?;
        let live = st
            .pid
            .filter(|&pid| is_group_or_pid_alive(pid, st.pgid, st.process_start))
            .map(|pid| (pid, st.pgid, st.process_start));
        // Transition out of "running" under RUNTIME_LOCK before signaling so concurrent status
        // probes (e.g. client-disconnect broadcasts on Windows) can never misclassify an
        // intentional stop as an unexpected crash ("faulted") and overwrite runtime.json.
        st.state = "stopping".to_owned();
        let _ = write_runtime(&st);
        live
    };

    if let Some((pid, pgid, process_start)) = target {
        was_running = true;
        signal_pid(pid, pgid, process_start, false);
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline && is_group_or_pid_alive(pid, pgid, process_start) {
            thread::sleep(Duration::from_millis(50));
        }
        if is_group_or_pid_alive(pid, pgid, process_start) {
            forced = true;
            signal_pid(pid, pgid, process_start, true);
            let kill_wait = Instant::now() + Duration::from_millis(500);
            while Instant::now() < kill_wait && is_group_or_pid_alive(pid, pgid, process_start) {
                thread::sleep(Duration::from_millis(25));
            }
        }
    }

    {
        let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = read_runtime(id)?;
        st.pid = None;
        st.pgid = None;
        st.process_start = None;
        st.state = "stopped".to_owned();
        st.last_error = None;
        st.web_url = None;
        write_runtime(&st)?;
    }

    Ok(json!({
        "id": id,
        "stopped": true,
        "was_running": was_running,
        "forced": forced
    }))
}

pub(crate) fn status_one_enriched(id: &str, live: Option<&LiveAddonMetrics>) -> Result<Value> {
    let installed = registry::load_installed(id).ok();
    let (st, alive) = {
        let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = read_runtime(id)?;
        let alive = st.pid.is_some_and(|p| is_pid_alive(p, st.process_start));
        let supervised = live.is_some_and(|m| m.supervised);
        if !alive && !supervised && st.state == "running" {
            let tail = read_stderr_tail(id);
            let detail = tail
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| format!("Process exited unexpectedly: {}", l.trim()))
                .unwrap_or_else(|| "Process exited unexpectedly".to_owned());
            st.state = "faulted".to_owned();
            st.last_error = Some(detail);
            st.stderr_tail = tail;
            st.pid = None;
            st.pgid = None;
            st.process_start = None;
            st.web_url = None;
            let _ = write_runtime(&st);
        }
        (st, alive)
    };
    let now = time::now_u64();
    let recent_restarts = st
        .restarts
        .iter()
        .filter(|&&t| now.saturating_sub(t) <= RESTART_WINDOW_SECS)
        .count();
    let reg_entry = installed.as_ref().map(|(e, _, _)| e);
    let manifest = installed.as_ref().map(|(_, m, _)| m);
    let grant = installed.as_ref().map(|(_, _, g)| g);
    let install_dir = reg_entry
        .and_then(registry::installed_root)
        .map(|p| p.to_string_lossy().into_owned());
    let connected = live.is_some_and(|m| m.connected);
    let state = if alive || connected {
        "running"
    } else if !st.state.is_empty() {
        st.state.as_str()
    } else {
        reg_entry.as_ref().map_or("stopped", |e| e.state.as_str())
    };
    let tail_lines = if !st.stderr_tail.is_empty() {
        st.stderr_tail.len()
    } else {
        read_stderr_tail(id).len()
    };
    let web_url = live
        .and_then(|m| m.web_url.clone())
        .or_else(|| if alive { st.web_url.clone() } else { None });
    let last_error = st
        .last_error
        .clone()
        .or_else(|| live.and_then(|m| m.last_error.clone()));
    Ok(json!({
        "id": id,
        "name": manifest.map(|m| m.name.as_str()).or_else(|| reg_entry.map(|e| e.name.as_str())),
        "version": manifest.map(|m| m.version.as_str()).or_else(|| reg_entry.map(|e| e.version.as_str())).unwrap_or(st.version.as_str()),
        "description": manifest.map(|m| m.description.as_str()).or_else(|| reg_entry.map(|e| e.description.as_str())),
        "mode": manifest.map(|m| m.mode).or_else(|| reg_entry.map(|e| e.mode)),
        "publisher": reg_entry.map(|e| &e.publisher),
        "unsigned": reg_entry.is_some_and(|e| e.unsigned),
        "linked": reg_entry.is_some_and(|e| e.linked_dir.is_some()),
        "enabled": reg_entry.is_some_and(|e| e.enabled),
        "auto_start": reg_entry.is_some_and(|e| e.auto_start),
        "requires": manifest.map(|m| &m.requires).cloned().unwrap_or_default(),
        "optional": manifest.map(|m| &m.optional).cloned().unwrap_or_default(),
        "granted": grant.map(|g| &g.granted).cloned().unwrap_or_default(),
        "grant_epoch": grant.map_or(0, |g| g.grant_epoch),
        "board_scope": grant.map(|g| &g.board_scope),
        "retention": grant.map(|g| g.retention.as_str()),
        "panels": manifest.map(|m| &m.ui.panels).cloned().unwrap_or_default(),
        "slots": manifest.map(|m| &m.ui.slots).cloned().unwrap_or_default(),
        "install_dir": install_dir,
        "state": state,
        "running": alive || connected,
        "pid": if alive { st.pid } else { None },
        "started_at": if alive { Some(st.started_at) } else { None },
        "restarts": recent_restarts,
        "connected": connected,
        "lag": live.map_or(0, |m| m.lag),
        "accepted": live.map_or(0, |m| m.accepted),
        "dropped": live.map_or(0, |m| m.dropped),
        "web_url": web_url,
        "last_error": last_error,
        "stderr_lines": tail_lines
    }))
}

pub(crate) fn status_all_with_metrics(
    bus_pid: Option<u32>,
    metrics: &HashMap<String, LiveAddonMetrics>,
) -> Result<Value> {
    let ids = registry::entry_ids()?;
    let mut items = Vec::with_capacity(ids.len());
    for addon_id in ids {
        if let Ok(s) = status_one_enriched(&addon_id, metrics.get(&addon_id)) {
            items.push(s);
        }
    }
    let _ = fs::metadata(runtime_dir()?);
    Ok(json!({
        "v": manifest::PROTOCOL,
        "bus_running": bus_pid.is_some(),
        "bus_pid": bus_pid,
        "addons": items
    }))
}

pub(crate) fn live_status_map() -> HashMap<String, Value> {
    let mut map = HashMap::new();
    let val = if bus::read_bus_file().ok().flatten().is_some() {
        bus::control_status(None).ok().flatten()
    } else {
        None
    };
    if let Some(v) = val {
        if let Some(arr) = v.get("addons").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    map.insert(id.to_owned(), item.clone());
                }
            }
            return map;
        }
    }
    if let Ok(ids) = registry::entry_ids() {
        for id in ids {
            if let Ok(item) = status_one_enriched(&id, None) {
                map.insert(id, item);
            }
        }
    }
    map
}

pub(crate) fn status(id: Option<&str>) -> Result<Value> {
    let bus_info = bus::read_bus_file()?;
    if bus_info.is_some() {
        if let Ok(Some(live)) = bus::control_status(id) {
            return Ok(live);
        }
    }
    if let Some(addon_id) = id {
        let mut s = status_one_enriched(addon_id, None)?;
        s["bus_running"] = json!(bus_info.is_some());
        return Ok(s);
    }
    status_all_with_metrics(bus_info.as_ref().map(|b| b.pid), &HashMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_pid_alive_rejects_pid_zero_and_one() {
        assert!(!is_pid_alive(0, None));
        assert!(!is_pid_alive(1, None));
        assert!(is_pid_alive(std::process::id(), None));
    }

    #[cfg(unix)]
    #[test]
    fn unix_supervisor_detaches_pgid_kills_surviving_descendant_and_reports_crash() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
                    None => std::env::remove_var("ENTOMATICA_HOME"),
                }
            }
        }

        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        // Place test dir under target/ so scripts remain executable on hosts where /tmp is mounted noexec.
        let exec_base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp");
        fs::create_dir_all(&exec_base)?;
        let tmp = tempfile::Builder::new().prefix("sup-pgid-").tempdir_in(&exec_base)?;
        let home = tmp.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home);

        let target = platform_target().expect("linux target");
        let bundle = tmp.path().join("bundle");
        let rel_bin = format!("bin/{target}/agent");
        let bin_path = bundle.join(&rel_bin);
        fs::create_dir_all(bin_path.parent().unwrap())?;
        // Script spawns a child that ignores SIGTERM and records both PIDs + child PGID,
        // while the leader exits cleanly on SIGTERM.
        let pid_file = tmp.path().join("desc.pid");
        let script = format!(
            "#!/bin/sh\n\
             (trap '' TERM; sleep 60) &\n\
             child=$!\n\
             printf '%s %s\\n' \"$$\" \"$child\" > \"{}\"\n\
             trap 'exit 0' TERM\n\
             while :; do sleep 1; done\n",
            pid_file.display()
        );
        fs::write(&bin_path, script)?;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755))?;
        fs::write(
            bundle.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.pgid-test",
                "name": "PGID Test",
                "version": "0.1.0",
                "description": "Supervisor pgid test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "bundle",
                "entry": { target: rel_bin },
                "requires": ["telemetry.lifecycle"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::install(&bundle)?;
        registry::enable(
            "example.pgid-test",
            &["telemetry.lifecycle".to_owned()],
            false,
            None,
            false,
            Some("volatile"),
        )?;

        let started = start("example.pgid-test")?;
        let leader_pid = started["pid"].as_u64().expect("pid") as u32;

        // Wait for script to write leader and descendant PIDs.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut child_pid = None;
        while Instant::now() < deadline {
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                let parts: Vec<u32> = raw
                    .split_whitespace()
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if parts.len() == 2 {
                    child_pid = Some(parts[1]);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        let child_pid = child_pid.expect("descendant pid recorded");

        // Verify leader was detached into its own process group (pgid == leader_pid != our pgid).
        // SAFETY: getpgid is read-only.
        let leader_pgid = unsafe { libc::getpgid(leader_pid as libc::pid_t) };
        let my_pgid = unsafe { libc::getpgid(0) };
        assert_eq!(leader_pgid, leader_pid as libc::pid_t);
        assert_ne!(leader_pgid, my_pgid);
        assert!(is_pid_alive(child_pid, None));

        // Stop must escalate to SIGKILL for the surviving descendant even after leader exits on SIGTERM.
        let stopped = stop("example.pgid-test")?;
        assert_eq!(stopped["was_running"], true);
        assert_eq!(stopped["forced"], true);
        // Wait briefly for reaper.
        let wait_dead = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_dead && is_pid_alive(child_pid, None) {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(!is_pid_alive(child_pid, None), "surviving descendant was orphaned");

        // Simulate post-start crash after short-lived CLI exited: state is still "running" with a dead PID.
        let mut st = read_runtime("example.pgid-test")?;
        st.state = "running".to_owned();
        st.pid = Some(u32::MAX - 1);
        st.process_start = Some(1);
        write_runtime(&st)?;
        fs::write(stderr_log_file("example.pgid-test")?, "fatal: boom\n")?;

        let after_crash = status(Some("example.pgid-test"))?;
        assert_eq!(after_crash["state"], "faulted");
        assert_eq!(after_crash["running"], false);
        assert!(after_crash["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("fatal: boom")));
        Ok(())
    }

    #[test]
    fn node_entry_receives_addon_env_and_daemon_supervisor_restarts_then_faults() -> Result<()> {
        if program::find(std::ffi::OsStr::new("node")).is_err() {
            return Ok(());
        }
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
                    None => std::env::remove_var("ENTOMATICA_HOME"),
                }
            }
        }
        struct RestoreTask(Option<std::ffi::OsString>);
        impl Drop for RestoreTask {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
                    None => std::env::remove_var("ENTOMATICA_TASK"),
                }
            }
        }

        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreHome(std::env::var_os("ENTOMATICA_HOME"));
        let _restore_task = RestoreTask(std::env::var_os("ENTOMATICA_TASK"));
        let tmp = tempfile::tempdir()?;
        let root = path::plain_path(&tmp.path().canonicalize()?);
        let home = root.join("home");
        fs::create_dir_all(&home)?;
        std::env::set_var("ENTOMATICA_HOME", &home);
        std::env::remove_var("ENTOMATICA_TASK");

        // 1. Linked Node add-on records its received env vars and stays alive until SIGTERM.
        let addon_dir = root.join("node-addon");
        fs::create_dir_all(&addon_dir)?;
        let env_out = root.join("env.json");
        let script = format!(
            "const fs = require('node:fs');\n\
             fs.writeFileSync({}, JSON.stringify({{\n\
               bus: process.env.ENTOMATICA_ADDON_BUS,\n\
               id: process.env.ENTOMATICA_ADDON_ID,\n\
               data: process.env.ENTOMATICA_ADDON_DATA_DIR,\n\
               dir: process.env.ENTOMATICA_ADDON_DIR\n\
             }}));\n\
             process.on('SIGTERM', () => process.exit(0));\n\
             setInterval(() => {{}}, 1000);\n",
            serde_json::to_string(&env_out.to_string_lossy().into_owned())?
        );
        fs::write(addon_dir.join("addon.js"), script)?;
        fs::write(
            addon_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.node-sup",
                "name": "Node Sup",
                "version": "1.0.0",
                "description": "Node supervisor test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "hybrid",
                "entry": { "node": "addon.js" },
                "requires": ["board.tasks"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::link(&addon_dir)?;
        registry::enable(
            "example.node-sup",
            &["board.tasks".into()],
            false,
            None,
            true,
            Some("volatile"),
        )?;

        let sup = DaemonSupervisor::new();
        let started = sup.auto_start_enabled();
        assert_eq!(started, vec!["example.node-sup".to_owned()]);

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !env_out.exists() {
            thread::sleep(Duration::from_millis(25));
        }
        ensure!(
            env_out.exists(),
            "node add-on did not write env.json; stderr={:?}",
            read_stderr_tail("example.node-sup")
        );
        let recorded: Value = serde_json::from_str(&fs::read_to_string(&env_out)?)?;
        assert_eq!(recorded["id"], "example.node-sup");
        assert!(recorded["bus"].as_str().is_some_and(|s| s.ends_with("bus.json")));
        assert!(recorded["data"].as_str().is_some_and(|s| s.contains("example.node-sup")));
        assert_eq!(
            PathBuf::from(recorded["dir"].as_str().unwrap_or("")).canonicalize()?,
            addon_dir.canonicalize()?
        );

        let stopped = sup.stop_addon("example.node-sup")?;
        assert_eq!(stopped["stopped"], true);
        assert_eq!(stopped["was_running"], true);

        // 2. Crashing Node add-on triggers backoff restart and eventually faults at 3 restarts in 60s.
        let crash_dir = root.join("crash-addon");
        fs::create_dir_all(&crash_dir)?;
        fs::write(crash_dir.join("crash.js"), "console.error('boom-crash'); process.exit(2);\n")?;
        fs::write(
            crash_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": 2,
                "id": "example.crash-sup",
                "name": "Crash Sup",
                "version": "1.0.0",
                "description": "Crash backoff test",
                "publisher": { "name": "Test", "ed25519": null },
                "mode": "bundle",
                "entry": { "node": "crash.js" },
                "requires": ["board.tasks"],
                "optional": [],
                "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
            }))?,
        )?;
        registry::link(&crash_dir)?;
        registry::enable(
            "example.crash-sup",
            &["board.tasks".into()],
            false,
            None,
            true,
            Some("volatile"),
        )?;

        sup.start_addon("example.crash-sup")?;
        // Wait for crash #1 -> tick marks restarting, then wait through backoff restarts #2 & #3 -> faulted.
        let fault_deadline = Instant::now() + Duration::from_secs(20);
        let mut saw_restarting = false;
        let mut faulted = false;
        while Instant::now() < fault_deadline {
            let _ = sup.tick();
            let supervised = sup.supervised_ids().iter().any(|s| s == "example.crash-sup");
            let metrics = LiveAddonMetrics {
                supervised,
                ..LiveAddonMetrics::default()
            };
            let cur = status_one_enriched("example.crash-sup", Some(&metrics))?;
            if cur["state"] == "restarting" {
                saw_restarting = true;
            }
            if cur["state"] == "faulted" {
                faulted = true;
                assert!(
                    cur["last_error"]
                        .as_str()
                        .is_some_and(|e| e.contains("3 restarts")),
                    "unexpected fault error: {:?}",
                    cur["last_error"]
                );
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(saw_restarting, "expected supervisor to schedule backoff restart");
        assert!(faulted, "expected supervisor to fault after 3 crashes in 60s");
        sup.stop_all();
        Ok(())
    }
}
