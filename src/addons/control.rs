//! One foreground owner per board. A control file conveys stop/revoke, never
//! authority to launch. No task data, package location or keys are persisted.
use super::session::Access;
use super::{grants, journal, package, projection::Projector, session, Board, LIFECYCLE, PROTOCOL};
use crate::{
    home,
    util::{fsx, path},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File, TryLockError},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

// Only categorical events in the foreground process. The last 64 entries
// accompany its final response. Earlier entries are counted as omitted.
#[derive(Default, Serialize)]
struct Audit {
    entries: VecDeque<Value>,
    omitted: u64,
}

impl Audit {
    fn record(&mut self, entry: Value) {
        if self.entries.len() == 64 {
            self.entries.pop_front();
            self.omitted = self.omitted.saturating_add(1);
        }
        self.entries.push_back(entry);
    }
}

// A host candidate may attempt launch only on an accepted target. The native
// launcher must still enforce every control on each start, with no fallback.
pub(super) fn available() -> bool {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    ))]
    {
        super::linux::probe_available()
    }
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    )))]
    {
        false
    }
}
pub(super) fn isolation() -> &'static str {
    if available() {
        "linux-namespaces-landlock-seccomp"
    } else {
        "unavailable"
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
type Child = super::windows::NativeChild;
#[cfg(not(all(windows, target_arch = "x86_64")))]
type Child = std::process::Child;

fn launch(image: &[u8]) -> Result<Child> {
    ensure!(available(), "isolation_unavailable");
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    ))]
    {
        super::linux::launch(image)
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        super::windows::launch(image)
    }
    #[cfg(not(any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            target_pointer_width = "64"
        ),
        all(windows, target_arch = "x86_64")
    )))]
    {
        let _ = image;
        bail!("isolation_unavailable")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    state: String,
    id: String,
    version: String,
    generation: u64,
    #[serde(default)]
    journal_epoch: u64,
    lag: usize,
    gaps: u64,
    last_stop: String,
}

impl Status {
    fn empty() -> Self {
        Self {
            state: "stopped".into(),
            id: String::new(),
            version: String::new(),
            generation: 0,
            journal_epoch: 0,
            lag: 0,
            gaps: 0,
            last_stop: String::new(),
        }
    }

    fn live(&self) -> bool {
        matches!(
            self.state.as_str(),
            "starting" | "active" | "stale" | "stopping"
        )
    }

    fn finish(&mut self, reason: &str) {
        self.state = match reason {
            "stop" => "stopped",
            "revoked" => "revoked",
            _ => "faulted",
        }
        .into();
        self.last_stop = reason.into();
        self.id.clear();
        self.version.clear();
        self.lag = 0;
        self.generation = 0;
    }

    fn public(&self) -> Value {
        let topics = if self.live() && self.state != "stopping" {
            vec![LIFECYCLE]
        } else {
            vec![]
        };
        json!({"state":self.state,"id":self.id,"version":self.version,"topics":topics,
            "lag":self.lag,"gaps":self.gaps,"last_stop":self.last_stop,"isolation":isolation(),
            "available":available(),"retention":"session",
            "cleanup_required":self.journal_epoch != 0 && !self.live()})
    }
}

struct Control(PathBuf);
impl Control {
    fn open(project: &Path) -> Result<Self> {
        let folder = home::folder("addons")?.canonicalize()?;
        ensure!(
            !path::path_inside(&folder, project),
            "Add-on state must be outside the project"
        );
        let key = Sha256::digest(path::norm_key(project).as_bytes());
        Ok(Self(folder.join(format!("{key:x}"))))
    }

    fn file(&self, suffix: &str) -> Result<File> {
        Ok(fsx::open_private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.with_extension(suffix))?)
    }

    fn owner(&self) -> Result<Option<File>> {
        let file = self.file("owner")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    fn read(&self) -> Result<Status> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Status::empty()),
            Err(e) => Err(e.into()),
        }
    }

    fn update<T>(&self, f: impl FnOnce(&mut Status) -> Result<T>) -> Result<T> {
        let lock = self.file("control")?;
        // A concurrent status read must not normally revoke a running session.
        // Give a short control-file write time to finish without hanging on a lost owner.
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1))
                }
                _ => bail!("unavailable"),
            }
        }
        let mut current = self.read()?;
        let before = serde_json::to_vec(&current)?;
        let result = f(&mut current)?;
        let after = serde_json::to_vec(&current)?;
        if before != after {
            fsx::atomic_write_private(&self.0, &after)?;
        }
        Ok(result)
    }

    fn command(&self, project: &Path, command: &str) -> Result<Value> {
        self.update(|s| {
            let idle = self.owner()?.is_some();
            if idle && s.live() {
                s.gaps = s.gaps.saturating_add(1);
                s.finish("interrupted");
            }
            match command {
                "status" | "grants" => (),
                "stop" if s.live() => s.state = "stopping".into(),
                "stop" => (),
                "revoke" => s.finish("revoked"),
                "purge" => {
                    ensure!(idle, "Stop the add-on before deleting its status");
                    if s.journal_epoch != 0 {
                        let board = Board::open_journal(project)?;
                        journal::cleanup(&board, s.journal_epoch)?;
                    }
                    *s = Status::empty();
                }
                _ => bail!("invalid_request"),
            }
            let mut response = s.public();
            if matches!(command, "stop" | "revoke" | "purge") {
                response["audit"] = json!([{"action":command}]);
            }
            Ok(response)
        })
    }
}

pub(crate) fn manage(project: &Path, command: &str) -> Result<Value> {
    Control::open(project)?.command(project, command)
}

pub(crate) fn select(project: &Path, dir: &Path, key: &str, digest: Option<&str>) -> Result<Value> {
    let verified = package::verify(dir, project, key)?;
    let m = &verified.manifest;
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    ))]
    let supported_image = super::linux::static_image(&verified.image);
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64"
    )))]
    let supported_image = true;
    let compatible = supported_image
        && m.requires.iter().all(|t| t == LIFECYCLE)
        && m.requires.iter().chain(&m.optional).any(|t| t == LIFECYCLE)
        && matches!(
            (
                std::env::consts::OS,
                std::env::consts::ARCH,
                verified.platform.as_str()
            ),
            ("windows", "x86_64", "windows-x64")
                | ("linux", "x86_64", "linux-x64")
                | ("linux", "aarch64", "linux-arm64")
        );
    let avail = available();
    let mut info = serde_json::to_value(m)?;
    info["digest"] = json!(verified.digest);
    info["publisher"] = json!(verified.publisher);
    info["platform"] = json!(verified.platform);
    info["compatible"] = json!(compatible);
    info["available"] = json!(avail);
    info["sample"] =
        json!({"task_id":"t1","event_id":"e1","revision":1,"state":"running","elapsed_ms":0});
    let Some(expected) = digest else {
        return Ok(info);
    };
    ensure!(compatible && expected == verified.digest, "denied");
    ensure!(avail, "isolation_unavailable");
    drop(verified);
    let board = Board::open_preview(project)?;
    board.conn().busy_timeout(Duration::from_millis(500))?;
    home::require(&board)?;
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "Interactive approval required"
    );
    eprintln!(
        "Board {project:?}\n{}",
        serde_json::to_string_pretty(&info)?
    );
    eprintln!("Allow only task.lifecycle for this local process to count tasks by state. No network. Session only. Ctrl+C stops delivery. Last stop reason and gap count remain until purge.");
    eprintln!("Allow a temporary board log of up to 256 task IDs and state changes, including deletions. It clears on stop. After a crash recording expires within 15 seconds. Use addons purge to clean up. SQLite pages or backups may retain copies. Type START WITH LOG to approve.");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ensure!(answer.trim_end() == "START WITH LOG", "denied");
    let checked = package::verify(dir, project, key)?;
    ensure!(checked.digest == expected, "denied");
    let writer = Board::open_journal(project)?;
    ensure!(home::mark(&board)? == home::mark(&writer)?, "revoked");
    supervise(&writer, &checked)
}

fn supervise(board: &Board, checked: &package::Verified) -> Result<Value> {
    let control = Control::open(&board.project)?;
    let (marker, trusted_path) = home::mark(board)?.context("denied")?;
    let stop = Arc::new(AtomicBool::new(false));
    let interrupt = stop.clone();
    ctrlc::set_handler(move || interrupt.store(true, Ordering::Release))?;
    #[cfg(unix)]
    let _unix_term = {
        static TERM_STOP: AtomicBool = AtomicBool::new(false);
        extern "C" fn on_term(_: libc::c_int) { TERM_STOP.store(true, Ordering::Release); }
        TERM_STOP.store(false, Ordering::Release);
        struct Guard(Option<libc::sigaction>, Option<libc::sigaction>);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: restores previously captured signal handlers.
                unsafe {
                    if let Some(p) = self.0 { libc::sigaction(libc::SIGTERM, &p, std::ptr::null_mut()); }
                    if let Some(p) = self.1 { libc::sigaction(libc::SIGHUP, &p, std::ptr::null_mut()); }
                }
            }
        }
        // SAFETY: installs async-signal-safe handler storing to static AtomicBool.
        let g = unsafe {
            let (mut pt, mut ph): (libc::sigaction, libc::sigaction) = (std::mem::zeroed(), std::mem::zeroed());
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_term as *const () as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            let ot = (libc::sigaction(libc::SIGTERM, &sa, &mut pt) == 0).then_some(pt);
            let oh = (libc::sigaction(libc::SIGHUP, &sa, &mut ph) == 0).then_some(ph);
            Guard(ot, oh)
        };
        (g, &TERM_STOP)
    };
    let stopped = || {
        #[cfg(unix)]
        if _unix_term.1.load(Ordering::Acquire) { return true; }
        stop.load(Ordering::Acquire)
    };
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("unavailable"))?;
    let epoch = (u64::from_ne_bytes(bytes) >> 1).max(1);
    let m = &checked.manifest;
    let _owner = control.update(|s| {
        let owner = control.owner()?.context("An add-on is already running")?;
        ensure!(
            !s.live() && s.journal_epoch == 0,
            "Check add-on status and purge interrupted sessions first"
        );
        *s = Status {
            state: "starting".into(),
            id: m.id.clone(),
            version: m.version.clone(),
            generation: epoch,
            journal_epoch: epoch,
            ..Status::empty()
        };
        Ok(owner)
    })?;
    let authorized = || {
        let Ok(s) = control.read() else {
            return Access::Revoked;
        };
        let granted = grants::allow_delivery(
            &grants::Grant {
                user_activated: s.live(),
                trusted: home::trusted_mark(&marker, &trusted_path),
                package_approved: s.id == m.id && s.version == m.version,
                approved_generation: epoch,
                current_generation: s.generation,
                protocol: PROTOCOL,
                isolated: available(),
                lifecycle_approved: true,
            },
            m,
            LIFECYCLE,
        );
        if !granted {
            Access::Revoked
        } else if s.state == "stopping" || stopped() {
            Access::Stopping
        } else {
            Access::Active
        }
    };
    let mut audit = Audit::default();
    audit.record(json!({"action":"approved","topics":[LIFECYCLE]}));
    let mut projector = Projector::new();
    let mut cleaned = false;
    let result = (|| -> Result<()> {
        ensure!(
            authorized() == Access::Active && home::trusted(board)?,
            "revoked"
        );
        let mut log = journal::Journal::begin(board, epoch)?;
        let run = (|| -> Result<()> {
            let mut initial = Some(log.initial(&mut projector)?);
            ensure!(
                authorized() == Access::Active && home::trusted(board)?,
                "revoked"
            );
            let child = launch(&checked.image)?;
            audit.record(json!({"action":"launched"}));
            session::run(
                child,
                &m.id,
                |status| {
                    let stopping = control.update(|s| {
                        ensure!(s.generation == epoch, "revoked");
                        if s.state == "stopping" || stopped() {
                            return Ok(true);
                        }
                        s.state = if status.stale {
                            "stale"
                        } else if status.active {
                            "active"
                        } else {
                            "starting"
                        }
                        .into();
                        if status.gaps != s.gaps {
                            eprintln!(
                                "Add-on coverage incomplete. Lost deliveries: {}",
                                status.gaps
                            );
                            audit.record(json!({"action":"loss","gaps":status.gaps}));
                        }
                        s.lag = status.lag;
                        s.gaps = status.gaps;
                        Ok(false)
                    })?;
                    if stopping {
                        return Ok(None);
                    }
                    ensure!(
                        authorized() != Access::Revoked && home::trusted(board)?,
                        "revoked"
                    );
                    if let Some(snapshot) = initial.take() {
                        return Ok(Some(session::Batch::Snapshot(snapshot)));
                    }
                    let rows = log.drain()?;
                    let changes = projector.project_changes(rows)?;
                    Ok(Some(session::Batch::Ordered(changes)))
                },
                authorized,
            )
        })();
        log.close()?;
        cleaned = true;
        run
    })();
    let mut final_status = control.update(|s| {
        if cleaned && s.journal_epoch == epoch {
            s.journal_epoch = 0;
        }
        if s.generation == epoch {
            let reason = if authorized() == Access::Revoked {
                "revoked"
            } else if result.is_err() {
                s.gaps = s.gaps.saturating_add(1);
                "fault"
            } else {
                "stop"
            };
            s.finish(reason);
        }
        Ok(s.public())
    })?;
    audit.record(json!({"action":"ended","reason":final_status["last_stop"]}));
    final_status["audit"] = serde_json::to_value(audit)?;
    if result.is_err() {
        eprintln!("{}", final_status["audit"]);
    }
    result?;
    Ok(final_status)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revoke_invalidates_pending_owner_and_crash_discloses_gap() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctl = Control(tmp.path().join("board"));
        let owner = ctl.owner()?.context("test owner")?;
        ctl.update(|s| {
            s.state = "active".into();
            s.generation = 3;
            Ok(())
        })?;
        assert!(ctl.owner()?.is_none());
        assert_eq!(ctl.command(tmp.path(), "stop")?["state"], "stopping");
        assert_eq!(ctl.command(tmp.path(), "revoke")?["topics"], json!([]));
        assert_eq!(ctl.read()?.generation, 0);
        assert!(ctl.command(tmp.path(), "purge").is_err());
        drop(owner);
        ctl.update(|s| {
            s.state = "starting".into();
            Ok(())
        })?;
        assert_eq!(ctl.command(tmp.path(), "status")?["gaps"], 1);
        assert_eq!(ctl.command(tmp.path(), "purge")?["last_stop"], "");
        Ok(())
    }
}
