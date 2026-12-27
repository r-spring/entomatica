//! Append-only agent chat board (F218); priority notes are parent-card or the user only.
//! SOURCE: `src/chat-board.ts` (r-spring/entomatical `development/entomatica` @ `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`,
//! GNU GPL version 3). Stored in SQLite with append-only triggers; caller delivers `notices`.

use crate::util::{cli::CliArgs, fsx::read_capped, path::is_symlink_or_reparse, sql::open_wal_db, time::now_i64};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{collections::HashMap, path::Path};

pub const CHAT_FILE: &str = "chat.sqlite3";
pub const CHAT_TEXT_CAP: usize = 8_000;
const CHAT_FILE_CAP: usize = 64 << 10;
pub const CHAT_MAX_TARGETS: usize = 10;
pub const CHAT_MAX_READ: u32 = 200;
pub const CHANNEL_ALL: &str = "all";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS chat (id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, sender_task INTEGER, channel TEXT NOT NULL, priority INTEGER NOT NULL CHECK(priority IN (0,1)), body TEXT NOT NULL) STRICT;
    CREATE INDEX IF NOT EXISTS chat_by_priority ON chat(priority, id);
    CREATE INDEX IF NOT EXISTS chat_by_sender ON chat(sender_task, id);
    CREATE INDEX IF NOT EXISTS chat_by_channel ON chat(channel, id);
    CREATE TABLE IF NOT EXISTS chat_targets (msg_id INTEGER NOT NULL, task_id INTEGER NOT NULL, PRIMARY KEY (task_id, msg_id)) WITHOUT ROWID;
    CREATE TRIGGER IF NOT EXISTS chat_no_update BEFORE UPDATE ON chat BEGIN SELECT RAISE(ABORT, 'chat is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS chat_no_delete BEFORE DELETE ON chat BEGIN SELECT RAISE(ABORT, 'chat is append-only'); END;
";

#[derive(Debug, Clone)]
pub struct ChatCard { pub id: u32, pub title: String, pub parent: Option<u32>, pub closed: bool }
impl ChatCard { pub fn is_parent(&self) -> bool { self.parent.is_none() } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub id: i64, pub at: i64, pub sender_task: Option<u32>,
    pub channel: String, pub priority: bool, pub body: String,
}

impl ChatMessage {
    pub fn targets(&self) -> Vec<u32> {
        let Some(list) = self.channel.strip_prefix("cards:").filter(|s| !s.trim().is_empty()) else { return Vec::new(); };
        list.split(',').filter_map(|s| s.trim().parse::<u32>().ok()).collect()
    }
    pub fn concerns(&self, card: u32) -> bool {
        self.channel == CHANNEL_ALL || self.sender_task == Some(card) || self.targets().contains(&card)
    }
    pub fn to_ui(&self, cards: &[ChatCard]) -> Value {
        let titles: HashMap<u32, &str> = cards.iter().map(|c| (c.id, c.title.as_str())).collect();
        let from = self.sender_task.map_or_else(|| json!("user"), |id| json!(id.to_string()));
        let from_title = self.sender_task.map_or_else(|| "the user".into(), |id| titles.get(&id).map_or_else(|| id.to_string(), |t| (*t).to_owned()));
        let targets = self.targets();
        let to = if self.channel == CHANNEL_ALL { json!("all") } else { json!(targets.iter().map(u32::to_string).collect::<Vec<_>>()) };
        let to_titles: Map<String, Value> = targets.iter().filter_map(|t| titles.get(t).map(|title| (t.to_string(), json!(title)))).collect();
        json!({ "id": self.id.to_string(), "seq": self.id, "at": self.at, "from": from, "fromTitle": from_title, "to": to, "toTitles": to_titles, "priority": self.priority, "text": self.body })
    }
}

pub fn open(state_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let conn = open_wal_db(&state_dir.join(CHAT_FILE), 5_000)?;
    ensure(&conn)?;
    Ok(conn)
}
pub fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    // Backfill chat_targets once for any legacy DB upgraded from before the index table existed.
    let missing: Vec<(i64, String)> = {
        let mut s = conn.prepare(
            "SELECT id, channel FROM chat WHERE channel LIKE 'cards:%' AND NOT EXISTS (SELECT 1 FROM chat_targets WHERE msg_id = chat.id)",
        )?;
        let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        rows
    };
    if !missing.is_empty() {
        let mut ins = conn.prepare("INSERT OR IGNORE INTO chat_targets (msg_id, task_id) VALUES (?1, ?2)")?;
        for (mid, ch) in missing {
            if let Some(list) = ch.strip_prefix("cards:") {
                for tid in list.split(',').filter_map(|x| x.trim().parse::<u32>().ok()) {
                    ins.execute(params![mid, tid])?;
                }
            }
        }
    }
    Ok(())
}

pub fn validate(cards: &[ChatCard], sender: Option<u32>, targets: &[u32], priority: bool) -> Result<String> {
    let find = |id: u32| cards.iter().find(|c| c.id == id).with_context(|| format!("No card {id} on this board."));
    if let Some(from) = sender {
        let card = find(from)?;
        ensure!(!priority || card.is_parent(), "Card {from} ({}) is a subtask; only parent cards or the user can send priority messages.", card.title);
    }
    let mut unique = Vec::new();
    for &t in targets { if !unique.contains(&t) { unique.push(t); } }
    if unique.is_empty() {
        ensure!(!priority, "Priority chat messages require at least one explicit parent card target (never all).");
        return Ok(CHANNEL_ALL.into());
    }
    ensure!(unique.len() <= CHAT_MAX_TARGETS, "At most {CHAT_MAX_TARGETS} target cards per chat message.");
    for &id in &unique {
        let card = find(id)?;
        ensure!(card.is_parent(), "Card {id} ({}) is a subtask; chat targets must be parent cards.", card.title);
        ensure!(!(priority && sender == Some(id)), "Cannot priority-target your own card.");
        ensure!(!(priority && card.closed), "Card {id} ({}) is closed and cannot receive priority messages.", card.title);
    }
    Ok(format!("cards:{}", unique.iter().map(u32::to_string).collect::<Vec<_>>().join(",")))
}

pub fn post(conn: &Connection, cards: &[ChatCard], sender: Option<u32>, targets: &[u32], priority: bool, body: &str) -> Result<ChatMessage> {
    let body = body.trim();
    ensure!(!body.is_empty(), "Chat message is empty.");
    ensure!(body.chars().count() <= CHAT_TEXT_CAP, "Chat message exceeds the {CHAT_TEXT_CAP}-character limit.");
    let (channel, at) = (validate(cards, sender, targets, priority)?, now_i64());
    let in_tx = !conn.is_autocommit();
    conn.execute_batch(if in_tx { "SAVEPOINT chat_post" } else { "BEGIN IMMEDIATE" })?;
    let res = (|| -> Result<i64> {
        conn.execute("INSERT INTO chat (at, sender_task, channel, priority, body) VALUES (?1,?2,?3,?4,?5)", params![at, sender, channel, priority as i64, body])?;
        let id = conn.last_insert_rowid();
        if let Some(list) = channel.strip_prefix("cards:") {
            let mut ins = conn.prepare_cached("INSERT OR IGNORE INTO chat_targets (msg_id, task_id) VALUES (?1, ?2)")?;
            for tid in list.split(',').filter_map(|s| s.trim().parse::<u32>().ok()) {
                ins.execute(params![id, tid])?;
            }
        }
        Ok(id)
    })();
    let id = match res {
        Ok(id) => { conn.execute_batch(if in_tx { "RELEASE SAVEPOINT chat_post" } else { "COMMIT" })?; id }
        Err(err) => { let _ = conn.execute_batch(if in_tx { "ROLLBACK TO SAVEPOINT chat_post; RELEASE SAVEPOINT chat_post" } else { "ROLLBACK" }); return Err(err); }
    };
    Ok(ChatMessage { id, at, sender_task: sender, channel, priority, body: body.into() })
}

#[derive(Debug, Clone, Default)]
pub struct ReadOptions { pub since: Option<i64>, pub priority_only: bool, pub card: Option<u32>, pub limit: Option<u32> }

/// Latest notes, oldest first. Bounded by SQL `LIMIT` using `chat_targets` index for `--mine`.
pub fn read(conn: &Connection, opts: &ReadOptions) -> Result<Vec<ChatMessage>> {
    let (limit, since, pri) = (opts.limit.unwrap_or(100).clamp(1, CHAT_MAX_READ) as i64, opts.since.unwrap_or(0), opts.priority_only as i64);
    let map_row = |r: &rusqlite::Row<'_>| Ok(ChatMessage {
        id: r.get(0)?, at: r.get(1)?, sender_task: r.get(2)?, channel: r.get(3)?, priority: r.get::<_, i64>(4)? != 0, body: r.get(5)?,
    });
    let mut list = match opts.card {
        None => {
            let mut stmt = conn.prepare_cached(
                "SELECT id, at, sender_task, channel, priority, body FROM chat WHERE id > ?1 AND (?2 = 0 OR priority = 1) ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![since, pri, limit], map_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
        Some(card) => {
            let mut stmt = conn.prepare_cached(
                "SELECT id, at, sender_task, channel, priority, body FROM chat
                 WHERE id > ?1 AND (?2 = 0 OR priority = 1)
                   AND (channel = 'all' OR sender_task = ?3 OR id IN (SELECT msg_id FROM chat_targets WHERE task_id = ?3))
                 ORDER BY id DESC LIMIT ?4",
            )?;
            let rows = stmt.query_map(params![since, pri, card, limit], map_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        }
    };
    list.reverse();
    Ok(list)
}

pub fn notices(msg: &ChatMessage, cards: &[ChatCard]) -> Vec<(u32, String)> {
    if !msg.priority { return Vec::new(); }
    let from = msg.sender_task.map_or_else(|| "the user".into(), |id| {
        cards.iter().find(|c| c.id == id).map_or_else(|| format!("Card {id}"), |c| format!("Card {id} ({})", c.title))
    });
    msg.targets().into_iter().map(|t| (t, format!("Entomatica priority chat from {from} (chat #{}): {}", msg.id, msg.body))).collect()
}

pub fn cli(conn: &Connection, cards: &[ChatCard], caller: Option<u32>, args: &[String]) -> Result<(String, Vec<(u32, String)>)> {
    let Some((verb, rest)) = args.split_first() else { bail!("usage: chat post|read ...") };
    match verb.as_str() {
        "post" => {
            let (mut targets, mut priority, mut json, mut words, mut text_file, mut it) = (Vec::new(), false, false, Vec::new(), None::<String>, rest.iter());
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--priority" => priority = true,
                    "--json" => json = true,
                    "--to" => {
                        let parsed: Vec<u32> = it.next().context("--to needs card ids")?.split(',').filter(|s| !s.trim().is_empty())
                            .map(|id| id.trim().parse::<u32>().with_context(|| format!("Invalid card id \"{id}\"."))).collect::<Result<_>>()?;
                        ensure!(!parsed.is_empty(), "--to needs at least one card id.");
                        targets.extend(parsed);
                    }
                    "--text-file" => {
                        let p = it.next().context("--text-file needs a path")?;
                        ensure!(text_file.is_none(), "chat post: --text-file may only be passed once");
                        text_file = Some(p.clone());
                    }
                    "--" => words.extend(it.by_ref().cloned()),
                    _ => words.push(a.clone()),
                }
            }
            let body = match text_file {
                Some(p) => {
                    ensure!(words.is_empty(), "chat post: use either --text-file or message text, not both");
                    let path = Path::new(&p);
                    let meta = std::fs::symlink_metadata(path).with_context(|| format!("reading --text-file {p}"))?;
                    ensure!(!is_symlink_or_reparse(path) && meta.is_file(), "--text-file {p} must be a regular file (not a symlink)");
                    ensure!(meta.len() <= CHAT_FILE_CAP as u64, "--text-file {p} exceeds {} KiB limit", CHAT_FILE_CAP >> 10);
                    let buf = read_capped(path, CHAT_FILE_CAP + 1).with_context(|| format!("reading --text-file {p}"))?;
                    ensure!(buf.len() <= CHAT_FILE_CAP, "--text-file {p} exceeds {} KiB limit", CHAT_FILE_CAP >> 10);
                    String::from_utf8(buf).with_context(|| format!("--text-file {p} is not valid UTF-8"))?
                }
                None => words.join(" "),
            };
            let msg = post(conn, cards, caller, &targets, priority, &body)?;
            if json { return Ok((serde_json::to_string(&msg.to_ui(cards))?, notices(&msg, cards))); }
            Ok((format!("Posted chat #{}{}.", msg.id, if msg.priority { " (priority)" } else { "" }), notices(&msg, cards)))
        }
        "read" => {
            let p = CliArgs::parse(rest, &["--since", "--limit"])?;
            p.reject_unknown(&["--since", "--limit", "--priority", "--mine", "--json"])?;
            if let Some(extra) = p.positional.first() { bail!("chat read: unknown option {extra}"); }
            let card = if p.has("--mine") {
                Some(caller.context("chat read: --mine is only available inside a card session")?)
            } else {
                None
            };
            let opts = ReadOptions {
                since: p.opt("--since").map(|s| s.parse::<i64>()).transpose()?,
                limit: p.opt_u32("--limit")?,
                priority_only: p.has("--priority"),
                card,
            };
            let list = read(conn, &opts)?;
            if p.has("--json") { return Ok((serde_json::to_string(&list.iter().map(|m| m.to_ui(cards)).collect::<Vec<_>>())?, Vec::new())); }
            let lines: Vec<String> = list.iter().map(|m| {
                let from = m.sender_task.map_or_else(|| "the user".into(), |id| cards.iter().find(|c| c.id == id).map_or_else(|| id.to_string(), |c| c.title.clone()));
                let to = if m.channel == CHANNEL_ALL { "all" } else { m.channel.trim_start_matches("cards:") };
                format!("#{} {from} -> {to}{}: {}", m.id, if m.priority { " [priority]" } else { "" }, m.body)
            }).collect();
            Ok((if lines.is_empty() { "No chat messages.".into() } else { lines.join("\n") }, Vec::new()))
        }
        other => bail!("chat: unknown command {other}; use post or read"),
    }
}
