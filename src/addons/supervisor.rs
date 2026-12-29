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
        let _ = (pgid, expected_start);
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

    let mut child = cmd
        .spawn()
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
    write_runtime(&st)?;

    let id_owned = id.to_owned();
    thread::spawn(move || {
        let status = child.wait();
        let tail = read_stderr_tail(&id_owned);
        if let Ok(mut cur) = read_runtime(&id_owned) {
            if cur.pid == Some(pid) && cur.process_start == p_start {
                cur.pid = None;
                cur.pgid = None;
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
        if is_group_or_pid_alive(pid, st.pgid, st.process_start) {
            was_running = true;
            signal_pid(pid, st.pgid, st.process_start, false);
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline && is_group_or_pid_alive(pid, st.pgid, st.process_start)
            {
                thread::sleep(Duration::from_millis(50));
            }
            if is_group_or_pid_alive(pid, st.pgid, st.process_start) {
                forced = true;
                signal_pid(pid, st.pgid, st.process_start, true);
                let kill_wait = Instant::now() + Duration::from_millis(500);
                while Instant::now() < kill_wait
                    && is_group_or_pid_alive(pid, st.pgid, st.process_start)
                {
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    st.pid = None;
    st.pgid = None;
    st.process_start = None;
    st.state = "stopped".to_owned();
    st.last_error = None;
    write_runtime(&st)?;

    Ok(json!({
        "id": id,
        "stopped": true,
        "was_running": was_running,
        "forced": forced
    }))
}

fn status_one(id: &str) -> Result<Value> {
    let installed = registry::load_installed(id).ok();
    let mut st = read_runtime(id)?;
    let alive = st.pid.is_some_and(|p| is_pid_alive(p, st.process_start));
    if !alive && st.state == "running" {
        // Explicit `stop()` transitions state to `"stopped"`. Finding a dead PID while state is
        // still `"running"` means the process died after the short-lived `start` CLI exited.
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
        let _ = write_runtime(&st);
    }
    let reg_entry = installed.as_ref().map(|(e, _, _)| e);
    let manifest = installed.as_ref().map(|(_, m, _)| m);
    let grant = installed.as_ref().map(|(_, _, g)| g);
    let install_dir = reg_entry
        .and_then(registry::installed_root)
        .map(|p| p.to_string_lossy().into_owned());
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
        "name": reg_entry.map(|e| e.name.as_str()),
        "version": reg_entry.map_or(st.version.as_str(), |e| e.version.as_str()),
        "description": reg_entry.map(|e| e.description.as_str()),
        "mode": reg_entry.map(|e| e.mode),
        "publisher": reg_entry.map(|e| &e.publisher),
        "unsigned": reg_entry.is_some_and(|e| e.unsigned),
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
}
