//! Opt-in, lease-limited capture. SQLite executes the triggers in the writer's
//! transaction, including when the writer is a different Entomatica process.
//! Only task ID and state are retained. A missed sequence is a visible gap.

use super::projection::Projector;
use crate::{board::Board, home};
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;
use std::time::{Duration, Instant};

const CAPACITY: i64 = 256;
const LEASE_SECONDS: i64 = 15;
type Changes = Vec<(u32, Option<String>)>;

/// All SQL names come from a host-generated numeric epoch, never package text.
struct Schema {
    name: String,
    objects: [(String, String); 4],
}

impl Schema {
    fn new(epoch: u64) -> Result<Self> {
        ensure!(epoch != 0, "invalid_request");
        let name = format!("entomatica_lifecycle_{epoch:016x}");
        // Sequence zero holds the high-water mark independently of the bounded rows.
        let table = format!(
            "CREATE TABLE {name} (seq INTEGER PRIMARY KEY, task INTEGER, state TEXT, head INTEGER, expires INTEGER) STRICT"
        );
        let trigger = |suffix: &str, operation: &str, condition: &str, id: &str, state: &str| {
            let trigger_name = format!("{name}_{suffix}");
            let definition = format!(
                "CREATE TRIGGER {trigger_name} AFTER {operation} ON tasks
                 WHEN {condition} EXISTS(
                   SELECT 1 FROM {name} WHERE seq=0 AND head<9223372036854775807
                   AND unixepoch()>=expires-{LEASE_SECONDS} AND unixepoch()<expires)
                 BEGIN
                   UPDATE {name} SET head=head+1 WHERE seq=0;
                   INSERT INTO {name}(seq,task,state) SELECT head,{id},{state} FROM {name} WHERE seq=0;
                   DELETE FROM {name} WHERE seq>0 AND seq=(SELECT head-{CAPACITY} FROM {name} WHERE seq=0);
                 END"
            );
            (trigger_name, definition)
        };
        let objects = [
            (name.clone(), table),
            trigger("add", "INSERT", "", "NEW.id", "NEW.state"),
            trigger(
                "change",
                "UPDATE OF state",
                "OLD.state IS NOT NEW.state AND",
                "NEW.id",
                "NEW.state",
            ),
            trigger("remove", "DELETE", "", "OLD.id", "NULL"),
        ];
        Ok(Self { name, objects })
    }

    fn present(&self, db: &Connection) -> Result<bool> {
        let mut found = 0;
        let mut query =
            db.prepare("SELECT sql FROM main.sqlite_schema WHERE name=?1 COLLATE NOCASE")?;
        for (name, definition) in &self.objects {
            let mut rows = query.query([name])?;
            if let Some(row) = rows.next()? {
                ensure!(
                    row.get_ref(0)?.as_str()? == definition && rows.next()?.is_none(),
                    "invalid journal schema"
                );
                found += 1;
            }
        }
        ensure!(
            found == 0 || found == self.objects.len(),
            "invalid journal schema"
        );
        Ok(found != 0)
    }

    fn install(&self, db: &Connection) -> Result<i64> {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        ensure!(!self.present(&tx)?, "journal already active");
        for (_, ddl) in &self.objects {
            tx.execute_batch(ddl)?;
        }
        let expires = tx.query_row(
            &format!(
                "INSERT INTO {}(seq,head,expires) VALUES(0,0,unixepoch()+?1) RETURNING expires",
                self.name
            ),
            [LEASE_SECONDS],
            |row| row.get(0),
        )?;
        ensure!(self.present(&tx)?, "invalid journal schema");
        tx.commit()?;
        Ok(expires)
    }

    fn remove(&self, db: &Connection) -> Result<()> {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        if self.present(&tx)? {
            // Refuse extra triggers, indexes and references (including foreign
            // keys). DROP TABLE must never cascade to user-owned objects.
            let references: i64 = tx.query_row(
                "SELECT count(*) FROM main.sqlite_schema
                 WHERE tbl_name=?1 COLLATE NOCASE OR instr(lower(sql),?1)>0",
                [&self.name],
                |row| row.get(0),
            )?;
            ensure!(references == 4, "unexpected journal dependency");
            for (name, _) in &self.objects[1..] {
                tx.execute_batch(&format!("DROP TRIGGER main.{name}"))?;
            }
            tx.execute_batch(&format!("DROP TABLE main.{}", self.name))?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// Caller holds the host ownership lock and supplies its stored crash epoch.
pub(super) fn cleanup(board: &Board, epoch: u64) -> Result<()> {
    Schema::new(epoch)?.remove(board.conn())
}

#[must_use]
pub(super) struct Journal<'a> {
    board: &'a Board,
    schema: Schema,
    expires: i64,
    renewed: Instant,
    cut: Option<i64>,
    seen_data_version: Option<i64>,
    seen_schema_version: Option<i64>,
    closed: bool,
}

fn pragma_i64(db: &Connection, name: &str) -> Result<i64> {
    Ok(db.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))?)
}

impl<'a> Journal<'a> {
    pub(super) fn begin(board: &'a Board, epoch: u64) -> Result<Self> {
        ensure!(home::trusted(board)?, "revoked");
        let schema = Schema::new(epoch)?;
        let renewed = Instant::now();
        let expires = schema.install(board.conn())?;
        Ok(Self {
            board,
            schema,
            expires,
            renewed,
            cut: None,
            seen_data_version: None,
            seen_schema_version: None,
            closed: false,
        })
    }

    pub(super) fn initial(&mut self, projector: &mut Projector) -> Result<Vec<Value>> {
        ensure!(self.cut.is_none(), "invalid_request");
        let db = self.board.conn();
        let dv = pragma_i64(db, "data_version")?;
        let sv = pragma_i64(db, "schema_version")?;
        let tx = db.unchecked_transaction()?;
        let (cut, _) = head(&tx, &self.schema, self.expires, self.renewed)?;
        // Projector uses this very connection, so the SELECT shares the cut.
        let initial = projector.snapshot(self.board)?;
        tx.commit()?;
        self.cut = Some(cut);
        self.seen_data_version = Some(dv);
        self.seen_schema_version = Some(sv);
        Ok(initial)
    }

    pub(super) fn drain(&mut self) -> Result<Changes> {
        ensure!(home::trusted(self.board)?, "revoked");
        let cut = self.cut.ok_or_else(|| anyhow::anyhow!("invalid_request"))?;
        let db = self.board.conn();
        // Keep ordinary polls read-only. Reserve a writer only when renewing.
        let renew = self.renewed.elapsed() >= Duration::from_secs(5);
        let dv = pragma_i64(db, "data_version")?;
        let sv = pragma_i64(db, "schema_version")?;
        if !renew && self.seen_data_version == Some(dv) && self.seen_schema_version == Some(sv) {
            return Ok(Vec::new());
        }
        let behavior = if renew {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = Transaction::new_unchecked(db, behavior)?;
        let (next, now) = head(&tx, &self.schema, self.expires, self.renewed)?;
        let changes = changes(&tx, &self.schema, cut, next)?;
        let started = Instant::now();
        if renew {
            ensure!(
                tx.execute(
                    &format!(
                        "UPDATE main.{} SET expires=?1 WHERE seq=0",
                        self.schema.name
                    ),
                    [now + LEASE_SECONDS],
                )? == 1,
                "cursor_expired"
            );
        }
        tx.commit()?;
        if renew {
            self.expires = now + LEASE_SECONDS;
            self.renewed = started;
        }
        ensure!(home::trusted(self.board)?, "revoked");
        self.cut = Some(next);
        self.seen_data_version = Some(dv);
        self.seen_schema_version = Some(sv);
        Ok(changes)
    }

    pub(super) fn close(mut self) -> Result<()> {
        self.schema.remove(self.board.conn())?;
        self.closed = true;
        Ok(())
    }
}

impl Drop for Journal<'_> {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.schema.remove(self.board.conn());
        }
    }
}

fn head(db: &Connection, schema: &Schema, expires: i64, renewed: Instant) -> Result<(i64, i64)> {
    ensure!(schema.present(db)?, "cursor_expired");
    let row: Option<(i64, i64)> = db.query_row(
        &format!(
            "SELECT head,unixepoch() FROM main.{} WHERE seq=0
             AND expires=?1 AND task IS NULL AND state IS NULL AND head>=0 AND head<9223372036854775807",
            schema.name
        ),
        [expires],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let (head, now) = row.ok_or_else(|| anyhow::anyhow!("cursor_expired"))?;
    ensure!(
        now >= expires - LEASE_SECONDS
            && now < expires
            && renewed.elapsed() < Duration::from_secs(LEASE_SECONDS as u64),
        "cursor_expired"
    );
    Ok((head, now))
}

fn changes(db: &Connection, schema: &Schema, cut: i64, head: i64) -> Result<Changes> {
    ensure!(head >= cut, "cursor_expired");
    ensure!(head - cut <= CAPACITY, "overflow");
    let mut stmt = db.prepare(&format!(
        "SELECT seq,task,state FROM main.{} WHERE seq>?1 ORDER BY seq",
        schema.name
    ))?;
    let mut rows = stmt.query([cut])?;
    let mut sequence = cut;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(
            sequence < head && row.get::<_, i64>(0)? == sequence + 1,
            "cursor_expired"
        );
        let id: u32 = row.get(1)?;
        let state = row.get_ref(2)?.as_str_or_null()?;
        ensure!(
            id != 0
                && matches!(
                    state,
                    None | Some("queued" | "starting" | "running" | "review" | "failed" | "done")
                ),
            "invalid_request"
        );
        output.push((id, state.map(str::to_owned)));
        sequence += 1;
    }
    ensure!(sequence == head, "cursor_expired");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_changes_only_with_a_bounded_lease_and_verified_cleanup() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("fixture.db");
        let db = Connection::open(&file)?;
        let writer = Connection::open(&file)?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF;
             CREATE TABLE tasks(id INTEGER PRIMARY KEY, state TEXT NOT NULL, title TEXT) STRICT;",
        )?;
        let schema = Schema::new(17)?;
        let start = Instant::now();
        let expires = schema.install(&db)?;
        writer.execute_batch(
            "PRAGMA trusted_schema=OFF;
             INSERT INTO tasks VALUES(7,'queued','private');
             BEGIN; UPDATE tasks SET state='done'; ROLLBACK;
             UPDATE tasks SET title='changed';
             UPDATE tasks SET state=state;
             BEGIN;
             UPDATE tasks SET state='starting';
             UPDATE tasks SET state='queued';
             DELETE FROM tasks;
             COMMIT;",
        )?;
        let (cut, _) = head(&db, &schema, expires, start)?;
        assert_eq!(
            changes(&db, &schema, 0, cut)?,
            vec![
                (7, Some("queued".into())),
                (7, Some("starting".into())),
                (7, Some("queued".into())),
                (7, None),
            ]
        );
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM ids WHERE id<257)
             INSERT INTO tasks(id,state) SELECT id,'running' FROM ids;",
        )?;
        let (latest, _) = head(&db, &schema, expires, start)?;
        assert!(changes(&db, &schema, cut, latest).is_err());
        assert_eq!(changes(&db, &schema, cut + 1, latest)?.len(), 256);
        let retained: i64 = db.query_row(
            &format!("SELECT count(*) FROM {} WHERE seq>0", schema.name),
            [],
            |row| row.get(0),
        )?;
        assert_eq!(retained, CAPACITY);
        db.execute(
            &format!(
                "UPDATE {} SET expires=unixepoch()-1 WHERE seq=0",
                schema.name
            ),
            [],
        )?;
        db.execute("UPDATE tasks SET state='review'", [])?;
        assert!(head(&db, &schema, expires, start).is_err());
        assert!(changes(&db, &schema, latest, latest)?.is_empty());
        schema.remove(&db)?;
        schema.remove(&db)?;
        db.execute(&format!("CREATE TABLE {}(unrelated TEXT)", schema.name), [])?;
        assert!(schema.remove(&db).is_err());
        db.execute(
            &format!("INSERT INTO {} VALUES('preserved')", schema.name),
            [],
        )?;
        Ok(())
    }
}
