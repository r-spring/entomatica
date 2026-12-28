//! Managed process supervisor for `bundle` and `hybrid` v2 add-ons.
//!
//! Stores per-add-on runtime metadata under `~/.entomatica/addons/runtime/<id>.json` so `start`,
//! `stop`, and `status` work cleanly across CLI invocations without a hidden daemon.

use super::bus;
use super::manifest::{self, Mode};
use super::registry;
use crate::home;
use crate::program;
use crate::util::{fsx, path, proc as uproc, time};
use crate::vault::redact_display;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const STDERR_RING_LINES: usize = 64;
const STOP_GRACE: Duration = Duration::from_secs(2);
const RESTART_WINDOW_SECS: u64 = 60;
const MAX_RESTARTS_IN_WINDOW: usize = 3;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RuntimeState {
    addon_id: String,
    version: String,
    #[serde(default)]
    pid: Option<u32>,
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

fn signal_pid(pid: u32, force: bool) {
    if pid <= 1 {
        return;
    }
    #[cfg(unix)]
    {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        let desc = program::family(pid);
        if let Ok(p) = libc::pid_t::try_from(pid) {
            // SAFETY: caller verified the PID matched its recorded start time.
            unsafe {
                libc::kill(p, sig);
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
        let Ok(tk) = program::find(std::ffi::OsStr::new("taskkill")) else {
            return;
        };
        let pid_s = pid.to_string();
        let mut cmd = Command::new(tk);
        uproc::windowless(&mut cmd).args(["/PID", &pid_s, "/T"]);
        if force {
            cmd.arg("/F");
        }
        let _ = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub(crate) fn start(id: &str) -> Result<Value> {
    let (entry, manifest, grant) = registry::load_installed(id)?;
    ensure!(
        entry.enabled && grant.enabled,
        "Add-on {id} is not enabled. Review its permissions and run  entomatica addons enable {id}"
    );

    let bus_path = bus::bus_file()?;
    let bus_running = bus::read_bus_file()?.is_some();

    if manifest.mode == Mode::Companion {
        return Ok(json!({
            "id": id,
            "mode": "companion",
            "state": "external",
            "bus_running": bus_running,
            "note": "Companion add-ons are launched externally and connect to the Entomatica Add-on Bus."
        }));
    }

    let mut st = read_runtime(id)?;
    if let Some(pid) = st.pid {
        if is_pid_alive(pid, st.process_start) {
            return Ok(json!({
                "id": id,
                "version": entry.version,
                "state": "running",
                "pid": pid,
                "already_running": true,
                "bus_running": bus_running
            }));
        }
    }

    let now = time::now_u64();
    st.restarts
        .retain(|&t| now.saturating_sub(t) <= RESTART_WINDOW_SECS);
    if st.restarts.len() >= MAX_RESTARTS_IN_WINDOW {
        st.state = "faulted".to_owned();
        st.last_error = Some("Exceeded 3 restarts in 60 seconds".to_owned());
        st.pid = None;
        st.process_start = None;
        write_runtime(&st)?;
        bail!("Add-on {id} faulted after 3 restarts in 60 seconds");
    }

    let target = platform_target()
        .context("This OS/architecture has no supported managed add-on target")?;
    let rel = manifest
        .entry
        .get(target)
        .with_context(|| format!("Add-on {id} does not declare an executable for {target}"))?;
    ensure!(manifest::valid_rel_path(rel), "Invalid executable path in manifest");
    let root = registry::installed_root(&entry)
        .with_context(|| format!("Add-on {id} has no installed bundle directory"))?;
    let bin = root.join(rel);
    ensure!(!path::is_symlink_or_reparse(&bin), "Refusing to execute symlinked add-on binary");
    ensure!(
        path::path_inside(&bin, &root),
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

    let data_dir = home::addons_data_dir(id)?;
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

    let mut cmd = Command::new(&bin);
    uproc::windowless(&mut cmd)
        .current_dir(&data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .env("ENTOMATICA_ADDON_BUS", bus_path.as_os_str())
        .env("ENTOMATICA_ADDON_ID", id)
        .env("ENTOMATICA_ADDON_DATA_DIR", data_dir.as_os_str());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting managed add-on {id}"))?;
    let pid = child.id();
    let p_start = program::process_start(pid);

    st.addon_id = id.to_owned();
    st.version = entry.version.clone();
    st.pid = Some(pid);
    st.process_start = p_start;
    st.started_at = now;
    st.state = "running".to_owned();
    st.restarts.push(now);
    st.last_error = None;
    st.stderr_tail.clear();
    write_runtime(&st)?;

    let id_owned = id.to_owned();
    thread::spawn(move || {
        let status = child.wait();
        let tail = read_stderr_tail(&id_owned);
        if let Ok(mut cur) = read_runtime(&id_owned) {
            if cur.pid == Some(pid) && cur.process_start == p_start {
                cur.pid = None;
                cur.process_start = None;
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

    Ok(json!({
        "id": id,
        "version": entry.version,
        "state": "running",
        "pid": pid,
        "bus_running": bus_running
    }))
}

pub(crate) fn stop(id: &str) -> Result<Value> {
    ensure!(manifest::valid_id(id), "Invalid add-on ID");
    let mut st = read_runtime(id)?;
    let mut was_running = false;
    let mut forced = false;

    if let Some(pid) = st.pid {
        if is_pid_alive(pid, st.process_start) {
            was_running = true;
            signal_pid(pid, false);
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline && is_pid_alive(pid, st.process_start) {
                thread::sleep(Duration::from_millis(50));
            }
            if is_pid_alive(pid, st.process_start) {
                forced = true;
                signal_pid(pid, true);
                let kill_wait = Instant::now() + Duration::from_millis(500);
                while Instant::now() < kill_wait && is_pid_alive(pid, st.process_start) {
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    st.pid = None;
    st.process_start = None;
    st.state = "stopped".to_owned();
    write_runtime(&st)?;

    Ok(json!({
        "id": id,
        "stopped": true,
        "was_running": was_running,
        "forced": forced
    }))
}

fn status_one(id: &str) -> Result<Value> {
    let reg_entry = registry::load_installed(id).ok().map(|(e, _, _)| e);
    let mut st = read_runtime(id)?;
    let alive = st.pid.is_some_and(|p| is_pid_alive(p, st.process_start));
    if !alive && st.state == "running" {
        st.state = "stopped".to_owned();
        st.pid = None;
        st.process_start = None;
        let _ = write_runtime(&st);
    }
    let state = if alive {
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
    Ok(json!({
        "id": id,
        "version": reg_entry.as_ref().map_or(st.version.as_str(), |e| e.version.as_str()),
        "state": state,
        "running": alive,
        "pid": if alive { st.pid } else { None },
        "started_at": if alive { Some(st.started_at) } else { None },
        "last_error": st.last_error,
        "stderr_lines": tail_lines
    }))
}

pub(crate) fn status(id: Option<&str>) -> Result<Value> {
    let bus_info = bus::read_bus_file()?;
    if let Some(addon_id) = id {
        let mut s = status_one(addon_id)?;
        s["bus_running"] = json!(bus_info.is_some());
        return Ok(s);
    }
    let ids = registry::entry_ids()?;
    let mut items = Vec::with_capacity(ids.len());
    for addon_id in ids {
        if let Ok(s) = status_one(&addon_id) {
            items.push(s);
        }
    }
    let _ = fs::metadata(runtime_dir()?);
    Ok(json!({
        "v": manifest::PROTOCOL,
        "bus_running": bus_info.is_some(),
        "bus_pid": bus_info.as_ref().map(|b| b.pid),
        "addons": items
    }))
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
}
