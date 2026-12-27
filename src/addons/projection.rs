//! One projection per workspace, package and grant epoch. No raw Task crosses this boundary.

use crate::{board::Board, home};
use anyhow::{anyhow, ensure, Result};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use std::{collections::HashMap, time::Instant};

// Exceeding this bound rejects the entire snapshot. Never present a partial board as complete.
const MAX_TASKS: usize = 4096;
const MAX_COUNTER: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Queued,
    Starting,
    Running,
    Review,
    Failed,
    Done,
}

impl State {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "queued" => Ok(Self::Queued),
            "starting" => Ok(Self::Starting),
            "running" => Ok(Self::Running),
            "review" => Ok(Self::Review),
            "failed" => Ok(Self::Failed),
            "done" => Ok(Self::Done),
            _ => Err(anyhow!("unsupported task state")),
        }
    }
}

#[derive(Clone, Serialize)]
struct Lifecycle {
    task_id: String,
    event_id: String,
    revision: u64,
    state: State,
    elapsed_ms: u64,
}

fn token() -> Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| anyhow!("unavailable"))?;
    Ok(format!("{:032x}", u128::from_le_bytes(random)))
}

const fn next_revision(revision: u64, elapsed_ms: u128) -> Option<u64> {
    if revision == 0 || revision >= MAX_COUNTER || elapsed_ms > MAX_COUNTER as u128 {
        None
    } else {
        Some(revision + 1)
    }
}

#[derive(Clone)]
struct Observation {
    first_seen: Instant,
    record: Lifecycle,
}

impl Observation {
    fn new(state: State, now: Instant) -> Result<Self> {
        Ok(Self {
            first_seen: now,
            record: Lifecycle {
                task_id: token()?,
                event_id: token()?,
                revision: 1,
                state,
                elapsed_ms: 0,
            },
        })
    }

    fn observe(&mut self, state: State, now: Instant) -> Result<()> {
        if state != self.record.state {
            // Time since first observation at the last observed transition. Neither historical
            // timestamps nor unrelated private edits should generate a revision.
            let elapsed = now.duration_since(self.first_seen).as_millis();
            self.record.revision =
                next_revision(self.record.revision, elapsed).ok_or_else(|| anyhow!("overflow"))?;
            self.record.elapsed_ms = u64::try_from(elapsed)?;
            self.record.state = state;
        }
        Ok(())
    }
}

#[must_use]
pub(super) struct Projector {
    observations: HashMap<u32, Observation>,
}

pub(super) enum Change {
    Upsert(Value),
    Removed(String),
}

impl Projector {
    pub(super) fn new() -> Self {
        Self {
            observations: HashMap::new(),
        }
    }

    pub(super) fn snapshot(&mut self, board: &Board) -> Result<Vec<Value>> {
        ensure!(home::trusted(board)?, "revoked");
        let records = self.read(board.conn(), Instant::now())?;
        ensure!(home::trusted(board)?, "revoked");
        Ok(records)
    }

    pub(super) fn project_changes(
        &mut self,
        rows: Vec<(u32, Option<String>)>,
    ) -> Result<Vec<Change>> {
        let mut changes = Vec::with_capacity(rows.len());
        for (id, state) in rows {
            let Some(state) = state else {
                let removed = self
                    .observations
                    .remove(&id)
                    .ok_or_else(|| anyhow!("cursor_expired"))?;
                changes.push(Change::Removed(removed.record.task_id));
                continue;
            };
            let state = State::parse(&state)?;
            let now = Instant::now();
            match self.observations.get_mut(&id) {
                Some(obs) => {
                    ensure!(obs.record.state != state, "cursor_expired");
                    obs.observe(state, now)?;
                }
                None => {
                    ensure!(self.observations.len() < MAX_TASKS, "overflow");
                    self.observations.insert(id, Observation::new(state, now)?);
                }
            }
            let obs = self
                .observations
                .get(&id)
                .ok_or_else(|| anyhow!("cursor_expired"))?;
            changes.push(Change::Upsert(serde_json::to_value(&obs.record)?));
        }
        Ok(changes)
    }

    #[cfg(test)]
    pub(super) fn synthetic(&mut self, db: &Connection, now: Instant) -> Result<Vec<Value>> {
        self.read(db, now)
    }

    fn read(&mut self, db: &Connection, now: Instant) -> Result<Vec<Value>> {
        // One SQLite statement gives a consistent cut. Build a replacement map so deleted
        // tasks disappear and a failed read never advances any revision.
        let mut stmt = db.prepare("SELECT id, state FROM tasks LIMIT ?1")?;
        let mut rows = stmt.query([MAX_TASKS + 1])?;
        let mut next = HashMap::new();
        while let Some(row) = rows.next()? {
            ensure!(next.len() < MAX_TASKS, "overflow");
            let id: u32 = row.get(0)?;
            let state = State::parse(row.get_ref(1)?.as_str()?)?;
            let observation = match self.observations.get(&id) {
                Some(previous) => {
                    let mut observation = previous.clone();
                    observation.observe(state, now)?;
                    observation
                }
                None => Observation::new(state, now)?,
            };
            ensure!(next.insert(id, observation).is_none(), "unavailable");
        }
        let mut records: Vec<_> = next.values().map(|item| &item.record).collect();
        records.sort_unstable_by(|a, b| a.task_id.cmp(&b.task_id));
        let output = records
            .into_iter()
            .map(serde_json::to_value)
            .collect::<serde_json::Result<Vec<_>>>()?;
        self.observations = next;
        Ok(output)
    }
}

#[cfg(kani)]
#[kani::proof]
fn lifecycle_revisions_are_bounded() {
    let (revision, elapsed) = (kani::any(), kani::any());
    match next_revision(revision, elapsed) {
        Some(next) => {
            assert!(revision > 0 && next > revision && next <= MAX_COUNTER);
            assert!(elapsed <= MAX_COUNTER as u128);
        }
        None => assert!(revision == 0 || revision >= MAX_COUNTER || elapsed > MAX_COUNTER as u128),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn lifecycle_projection_is_scoped_stable_and_minimal() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE tasks(id INTEGER PRIMARY KEY, state TEXT, title TEXT);
             INSERT INTO tasks VALUES(42, 'starting', 'hidden');",
        )?;
        let now = Instant::now();
        let later = now + Duration::from_millis(125);
        let mut scope = Projector::new();
        let first = scope.read(&db, now)?;
        let other = Projector::new().read(&db, now)?;
        assert_ne!(first[0]["task_id"], other[0]["task_id"]);
        assert_ne!(first[0]["event_id"], other[0]["event_id"]);
        db.execute("UPDATE tasks SET title='changed'", [])?;
        assert_eq!(scope.read(&db, later)?, first);
        db.execute("UPDATE tasks SET state='cancelled'", [])?;
        assert!(scope.read(&db, later).is_err());
        db.execute("UPDATE tasks SET state='done'", [])?;
        assert_eq!(
            scope.read(&db, later)?,
            vec![serde_json::json!({
                "task_id": first[0]["task_id"],
                "event_id": first[0]["event_id"],
                "state": "done",
                "elapsed_ms": 125,
                "revision": 2,
            })]
        );
        db.execute("DELETE FROM tasks", [])?;
        assert!(scope.read(&db, later)?.is_empty());
        Ok(())
    }
}
