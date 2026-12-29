//! The state of a board's measurement, and the commands that change it. The file only asks the
//! measuring process to pause or stop. It cannot start one.

use super::consent::Grant;
use super::store::Store;
use super::{summary, Provider};
use crate::board::Board;
use crate::home;
use crate::util::{fsx, path, time::now_i64};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a command waits for the measuring process to do what was asked.
const ANSWER: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    #[default]
    Off,
    Active,
    Paused,
    /// The process is gone and never said that it ended.
    Interrupted,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Want {
    #[default]
    Run,
    Pause,
    Stop,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(super) struct Progress {
    pub(super) tasks: u64,
    pub(super) calls: u64,
    pub(super) readings: u64,
    pub(super) set_aside: u64,
    pub(super) gaps: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Status {
    state: State,
    want: Want,
    /// Random for each start, so that an older process finds that it was replaced.
    generation: u64,
    grant: Grant,
    progress: Progress,
    last_stop: String,
}

pub(super) struct Control {
    folder: PathBuf,
}

impl Control {
    pub(super) fn of(board: &Board) -> Result<Self> {
        let (mark, _) = home::mark(board)?.context("This board is not marked as yours. Run  entomatica trust")?;
        let name = mark.file_name().context("This board's identity is damaged")?;
        let folder = home::folder("measurement")?.canonicalize()?.join(name);
        ensure!(!path::path_inside(&folder, &board.project), "Measurements must be kept outside the project");
        path::ensure_private_dir(&folder)?;
        Ok(Self { folder })
    }

    pub(super) fn store(&self) -> Store {
        Store::new(self.folder.join("kept"))
    }

    fn lock_file(&self, name: &str) -> Result<File> {
        let target = self.folder.join(name);
        ensure!(!path::is_symlink_or_reparse(&target), "Refusing to lock through a link");
        Ok(fsx::open_private_options().read(true).write(true).create(true).truncate(false).open(target)?)
    }

    /// The lock that the measuring process holds, or none while one does.
    fn owner(&self) -> Result<Option<File>> {
        let file = self.lock_file("owner")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }

    fn read(&self) -> Result<Status> {
        match fs::read(self.folder.join("status.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("This board's measurement status is damaged"),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Status::default()),
            Err(err) => Err(err.into()),
        }
    }

    fn update<T>(&self, change: impl FnOnce(&mut Status) -> Result<T>) -> Result<T> {
        let lock = self.lock_file("lock")?;
        lock.lock()?;
        let mut status = self.read()?;
        let before = status.clone();
        let result = change(&mut status)?;
        if status != before {
            fsx::write_json_atomic_private(&self.folder.join("status.json"), &status, false)?;
        }
        Ok(result)
    }

    /// The status, after noticing a process that is gone.
    fn settled(&self) -> Result<Status> {
        self.update(|status| {
            if matches!(status.state, State::Active | State::Paused) && self.owner()?.is_some() {
                status.state = State::Interrupted;
                status.last_stop = "interrupted".to_owned();
                status.progress.gaps += 1;
            }
            Ok(status.clone())
        })
    }

    fn public(&self) -> Result<Value> {
        let status = self.settled()?;
        let mut shown = json!({
            "state": status.state,
            "providers": status.grant.providers,
            "transcripts": status.grant.transcripts,
            "starts_counted": status.grant.starts_counted,
            "unreviewed": status.grant.unreviewed,
            "keep_days": status.grant.keep_days,
            "last_stop": status.last_stop,
            "can_keep": self.store().protect().is_ok(),
            "stored": self.store().stored()?,
        });
        if let (Some(shown), Value::Object(progress)) = (shown.as_object_mut(), serde_json::to_value(status.progress)?) {
            shown.extend(progress);
        }
        Ok(shown)
    }

    fn ask(&self, want: Want, reached: State) -> Result<()> {
        let status = self.settled()?;
        match (status.state, want) {
            (State::Off, Want::Stop) => return Ok(()),
            (State::Interrupted, Want::Stop) => {
                return self.update(|status| {
                    status.state = State::Off;
                    Ok(())
                });
            }
            (State::Off | State::Interrupted, _) => {
                bail!("Nothing is being measured on this board. Start it with  entomatica measure start")
            }
            _ => {}
        }
        let generation = status.generation;
        self.update(|status| {
            ensure!(status.generation == generation && status.want != Want::Stop, "This measurement is already stopping");
            status.want = want;
            Ok(())
        })?;
        let deadline = Instant::now() + ANSWER;
        while Instant::now() < deadline {
            let now = self.settled()?;
            if now.generation != generation || now.state == reached || now.state == State::Interrupted {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("The measuring terminal has not answered yet. It was asked, so look at it or try again")
    }

    // ---- From the measuring process

    /// Holds the board's one place for as long as the result lives.
    pub(super) fn begin(&self, grant: &Grant, generation: u64) -> Result<File> {
        self.update(|status| {
            let owner = self.owner()?.context("This board is being measured already")?;
            *status = Status { state: State::Active, generation, grant: grant.clone(), ..Status::default() };
            Ok(owner)
        })
    }

    /// What the user wants now, or none if this start is no longer the newest.
    pub(super) fn heard(&self, generation: u64) -> Result<Option<Want>> {
        // On Windows a file cannot always be read while another process replaces it.
        let lock = self.lock_file("lock")?;
        lock.lock_shared()?;
        let status = self.read()?;
        Ok((status.generation == generation).then_some(status.want))
    }

    pub(super) fn report(&self, generation: u64, state: State, progress: Progress) -> Result<()> {
        self.update(|status| {
            ensure!(status.generation == generation, "Another measurement replaced this one");
            (status.state, status.progress) = (state, progress);
            Ok(())
        })
    }

    pub(super) fn finish(&self, generation: u64, progress: Progress, why: &str) -> Result<()> {
        self.update(|status| {
            if status.generation == generation {
                (status.state, status.want, status.progress) = (State::Off, Want::Run, progress);
                why.clone_into(&mut status.last_stop);
            }
            Ok(())
        })
    }
}

fn open(project: &Path) -> Result<(Board, Control)> {
    let board = Board::open_preview(project)?;
    let control = Control::of(&board)?;
    control.store().prune(now_i64())?;
    Ok((board, control))
}

pub(crate) fn manage(project: &Path, command: &str) -> Result<Value> {
    let (_, control) = open(project)?;
    match command {
        "status" => {}
        "pause" => control.ask(Want::Pause, State::Paused)?,
        "resume" => control.ask(Want::Run, State::Active)?,
        "stop" => control.ask(Want::Stop, State::Off)?,
        "delete" => {
            let state = control.settled()?.state;
            ensure!(matches!(state, State::Off | State::Interrupted), "Stop measuring first, then delete");
            control.store().delete()?;
            control.update(|status| {
                *status = Status::default();
                Ok(())
            })?;
        }
        _ => bail!("Unknown measurement command"),
    }
    control.public()
}

/// A summary of everything kept. It has numbers and random identities only.
pub(crate) fn export(project: &Path) -> Result<Value> {
    let (_, control) = open(project)?;
    let (records, refused) = control.store().read()?;
    ensure!(!records.is_empty(), "Nothing is kept for this board. You choose how long to keep it when you start measuring");
    let mut summary = summary::of(&records);
    summary["refused_lines"] = json!(refused);
    Ok(summary)
}

/// The kept records that the shared contract has a place for, one frame a line.
pub(crate) fn export_events(project: &Path, out: &mut impl Write) -> Result<()> {
    let (_, control) = open(project)?;
    let (records, _) = control.store().read()?;
    ensure!(!records.is_empty(), "Nothing is kept for this board. You choose how long to keep it when you start measuring");
    let mut seq = 0;
    for record in &records {
        if let Some(frame) = record.frame(seq + 1) {
            seq += 1;
            writeln!(out, "{frame}")?;
        }
    }
    Ok(())
}

/// Leaves the user's own tag or verdict on the board, where the measuring process finds it.
pub(crate) fn note(project: &Path, task: u32, kind: &str, word: &str) -> Result<()> {
    let known: &[&str] = match kind {
        "tag" => &["clarification", "scope_change", "correction", "approval", "capacity", "environment", "other", "unknown"],
        "verdict" => &["pass", "partial", "rejected", "withdrawn"],
        _ => bail!("Unknown measurement command"),
    };
    ensure!(known.contains(&word), "Use one of: {}", known.join(", "));
    let (_, control) = open(project)?;
    let status = control.settled()?;
    ensure!(status.state == State::Active, "Nothing is being measured on this board now, so this would not be recorded");
    let mut board = Board::open(project)?;
    let provider = board.task(task)?.provider;
    let is_measured = Provider::of(&provider).is_some_and(|provider| status.grant.allows(provider));
    ensure!(is_measured, "Task #{task} is not being measured");
    board.record(task, &format!("measure.{kind}"), word)
}
