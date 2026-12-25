//! The agent chat board (F218): an append-only list of notes that any card, or the user, can post and
//! any card can read. A priority note is injected into the sessions it names, and only parents take
//! part in that: a subtask card can never send a priority note, and never receive one.
//!
//! SOURCE: src/chat-board.ts (r-spring/entomatical, branch
//! development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
//! its LICENSE file). Changes: stored in an SQLite table `chat` with triggers that refuse UPDATE and
//! DELETE instead of a JSONL file; card ids are this board's integers; the sender of a priority note
//! must also be a parent card or the user (the original only checked the targets); `read` pages by the
//! row id (`--since N`) and can keep only priority notes; delivery of priority notes is left to the
//! caller, which gets the notice text for each target from `notices`.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CHAT_FILE: &str = "chat.sqlite3";
pub const CHAT_TEXT_CAP: usize = 8_000;
pub const CHAT_MAX_TARGETS: usize = 10;
pub const CHAT_MAX_READ: u32 = 200;
pub const CHANNEL_ALL: &str = "all";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS chat (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        sender_task INTEGER,
        channel TEXT NOT NULL,
        priority INTEGER NOT NULL CHECK(priority IN (0,1)),
        body TEXT NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS chat_by_priority ON chat(priority, id);
    CREATE TRIGGER IF NOT EXISTS chat_no_update BEFORE UPDATE ON chat
        BEGIN SELECT RAISE(ABORT, 'chat is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS chat_no_delete BEFORE DELETE ON chat
        BEGIN SELECT RAISE(ABORT, 'chat is append-only'); END;
";

/// What the chat board needs to know about a card on the board.
#[derive(Debug, Clone)]
pub struct ChatCard {
    pub id: u32,
    pub title: String,
    /// The card that opened this one. A card with a parent is a subtask.
    pub parent: Option<u32>,
    /// Done or cancelled: it can no longer be injected into.
    pub closed: bool,
}

impl ChatCard {
    pub fn is_parent(&self) -> bool {
        self.parent.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub id: i64,
    pub at: i64,
    /// None when the user posted it.
    pub sender_task: Option<u32>,
    /// `all`, or `cards:3,5` for notes addressed to named parent cards.
    pub channel: String,
    pub priority: bool,
    pub body: String,
}

impl ChatMessage {
    /// The cards a note names, empty for a board-wide note.
    pub fn targets(&self) -> Vec<u32> {
        parse_channel(&self.channel)
    }

    /// Whether `card` should see this note when it reads only its own.
    pub fn concerns(&self, card: u32) -> bool {
        self.channel == CHANNEL_ALL || self.sender_task == Some(card) || self.targets().contains(&card)
    }

    /// The shape the sidebar's chat drawer draws (`state.chat`).
    pub fn to_ui(&self, cards: &[ChatCard]) -> serde_json::Value {
        let titles: HashMap<u32, &str> = cards.iter().map(|c| (c.id, c.title.as_str())).collect();
        let from = match self.sender_task {
            Some(id) => serde_json::json!(id.to_string()),
            None => serde_json::json!("user"),
        };
        let from_title = match self.sender_task {
            Some(id) => titles.get(&id).map(|t| t.to_string()).unwrap_or_else(|| id.to_string()),
            None => "the user".to_string(),
        };
        let targets = self.targets();
        let to = if targets.is_empty() {
            serde_json::json!("all")
        } else {
            serde_json::json!(targets.iter().map(|t| t.to_string()).collect::<Vec<_>>())
        };
        let to_titles: serde_json::Map<String, serde_json::Value> = targets
            .iter()
            .filter_map(|t| titles.get(t).map(|title| (t.to_string(), serde_json::json!(title))))
            .collect();
        serde_json::json!({
            "id": self.id.to_string(),
            "seq": self.id,
            "at": self.at,
            "from": from,
            "fromTitle": from_title,
            "to": to,
            "toTitles": to_titles,
            "priority": self.priority,
            "text": self.body,
        })
    }
}

fn parse_channel(channel: &str) -> Vec<u32> {
    let Some(list) = channel.strip_prefix("cards:") else {
        return Vec::new();
    };
    if list.trim().is_empty() {
        return Vec::new();
    }
    list.split(',')
        .map(|s| s.trim().parse::<u32>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap_or_default()
}

fn from_title(cards: &[ChatCard], sender: Option<u32>) -> String {
    match sender {
        Some(id) => cards
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| id.to_string()),
        None => "the user".to_string(),
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn enable_wal(conn: &Connection) -> Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
    Ok(())
}

/// Opens (creating it when missing) the chat file in a board's state folder.
pub fn open(state_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let conn = Connection::open(state_dir.join(CHAT_FILE))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    enable_wal(&conn)?;
    ensure(&conn)?;
    Ok(conn)
}

/// Adds the chat table to any connection. Safe to call more than once.
pub fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    Ok(())
}

/// Checks who may post what to whom. Returns the channel the note goes to.
pub fn validate(cards: &[ChatCard], sender: Option<u32>, targets: &[u32], priority: bool) -> Result<String> {
    let find = |id: u32| cards.iter().find(|c| c.id == id);
    if let Some(from) = sender {
        let Some(card) = find(from) else { bail!("No card {from} on this board.") };
        if priority && !card.is_parent() {
            bail!("Card {from} ({}) is a subtask; only parent cards or the user can send priority messages.", card.title);
        }
    }
    let mut unique: Vec<u32> = Vec::new();
    for &t in targets {
        if !unique.contains(&t) {
            unique.push(t);
        }
    }
    if unique.is_empty() {
        if priority {
            bail!("Priority chat messages require at least one explicit parent card target (never all).");
        }
        return Ok(CHANNEL_ALL.to_string());
    }
    if unique.len() > CHAT_MAX_TARGETS {
        bail!("At most {CHAT_MAX_TARGETS} target cards per chat message.");
    }
    for &id in &unique {
        let Some(card) = find(id) else { bail!("No card {id} on this board.") };
        if !card.is_parent() {
            bail!("Card {id} ({}) is a subtask; chat targets must be parent cards.", card.title);
        }
        if priority && sender == Some(id) {
            bail!("Cannot priority-target your own card.");
        }
        if priority && card.closed {
            bail!("Card {id} ({}) is closed and cannot receive priority messages.", card.title);
        }
    }
    Ok(format!("cards:{}", unique.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")))
}

/// Appends a note after checking it. The caller delivers `notices` for a priority note.
pub fn post(conn: &Connection, cards: &[ChatCard], sender: Option<u32>, targets: &[u32], priority: bool, body: &str) -> Result<ChatMessage> {
    let body = body.trim();
    if body.is_empty() {
        bail!("Chat message is empty.");
    }
    if body.chars().count() > CHAT_TEXT_CAP {
        bail!("Chat message exceeds the {CHAT_TEXT_CAP}-character limit.");
    }
    let channel = validate(cards, sender, targets, priority)?;
    let at = now();
    conn.execute(
        "INSERT INTO chat (at, sender_task, channel, priority, body) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![at, sender, channel, priority as i64, body],
    )?;
    Ok(ChatMessage { id: conn.last_insert_rowid(), at, sender_task: sender, channel, priority, body: body.to_string() })
}

#[derive(Debug, Clone, Default)]
pub struct ReadOptions {
    /// Only notes with a larger id.
    pub since: Option<i64>,
    pub priority_only: bool,
    /// Only notes to everyone, from this card, or naming it.
    pub card: Option<u32>,
    pub limit: Option<u32>,
}

/// The latest notes, oldest first.
pub fn read(conn: &Connection, opts: &ReadOptions) -> Result<Vec<ChatMessage>> {
    let limit = opts.limit.unwrap_or(100).clamp(1, CHAT_MAX_READ) as usize;
    let since = opts.since.unwrap_or(0);
    let pri = opts.priority_only as i64;
    let map_row = |r: &rusqlite::Row<'_>| {
        Ok(ChatMessage {
            id: r.get(0)?,
            at: r.get(1)?,
            sender_task: r.get(2)?,
            channel: r.get(3)?,
            priority: r.get::<_, i64>(4)? != 0,
            body: r.get(5)?,
        })
    };
    if opts.card.is_none() {
        let mut stmt = conn.prepare(
            "SELECT id, at, sender_task, channel, priority, body FROM chat
             WHERE id > ?1 AND (?2 = 0 OR priority = 1) ORDER BY id DESC LIMIT ?3",
        )?;
        let mut list: Vec<ChatMessage> = stmt
            .query_map(params![since, pri, limit as i64], map_row)?
            .collect::<rusqlite::Result<_>>()?;
        list.reverse();
        return Ok(list);
    }
    let mut stmt = conn.prepare(
        "SELECT id, at, sender_task, channel, priority, body FROM chat
         WHERE id > ?1 AND (?2 = 0 OR priority = 1) ORDER BY id",
    )?;
    let rows = stmt.query_map(params![since, pri], map_row)?;
    let mut list = Vec::new();
    for row in rows {
        let m = row?;
        if opts.card.is_none_or(|c| m.concerns(c)) {
            list.push(m);
        }
    }
    let skip = list.len().saturating_sub(limit);
    Ok(list.split_off(skip))
}

/// The text to inject into each target of a priority note. Empty for an ordinary note.
pub fn notices(msg: &ChatMessage, cards: &[ChatCard]) -> Vec<(u32, String)> {
    if !msg.priority {
        return Vec::new();
    }
    let from = match msg.sender_task {
        Some(id) => match cards.iter().find(|c| c.id == id) {
            Some(c) => format!("Card {id} ({})", c.title),
            None => format!("Card {id}"),
        },
        None => "the user".to_string(),
    };
    msg.targets()
        .into_iter()
        .map(|t| (t, format!("Entomatica priority chat from {from} (chat #{}): {}", msg.id, msg.body)))
        .collect()
}

/// `entomatica chat post|read ...`. Returns what to print and the notices to deliver.
///
/// post [--to 3,5] [--priority] (<text...> | --text-file <path>)
/// read [--since N] [--priority] [--mine] [--limit N] [--json]
pub fn cli(conn: &Connection, cards: &[ChatCard], caller: Option<u32>, args: &[String]) -> Result<(String, Vec<(u32, String)>)> {
    let Some((verb, rest)) = args.split_first() else { bail!("usage: chat post|read ...") };
    match verb.as_str() {
        "post" => {
            let (mut targets, mut priority, mut words, mut text_file) = (Vec::new(), false, Vec::new(), None::<String>);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--priority" => priority = true,
                    "--to" => {
                        let list = it.next().context("--to needs card ids")?;
                        let parsed: Vec<u32> = list
                            .split(',')
                            .filter(|s| !s.trim().is_empty())
                            .map(|id| id.trim().parse::<u32>().with_context(|| format!("Invalid card id \"{id}\".")))
                            .collect::<Result<_>>()?;
                        if parsed.is_empty() {
                            bail!("--to needs at least one card id.");
                        }
                        targets.extend(parsed);
                    }
                    "--text-file" => {
                        let path = it.next().context("--text-file needs a path")?;
                        if text_file.is_some() {
                            bail!("chat post: --text-file may only be passed once");
                        }
                        text_file = Some(path.clone());
                    }
                    "--" => words.extend(it.by_ref().cloned()),
                    _ => words.push(a.clone()),
                }
            }
            let body = match text_file {
                Some(path) => {
                    if !words.is_empty() {
                        bail!("chat post: use either --text-file or message text, not both");
                    }
                    std::fs::read_to_string(&path).with_context(|| format!("reading --text-file {path}"))?
                }
                None => words.join(" "),
            };
            let msg = post(conn, cards, caller, &targets, priority, &body)?;
            let out = format!("Posted chat #{}{}.", msg.id, if msg.priority { " (priority)" } else { "" });
            let notices = notices(&msg, cards);
            Ok((out, notices))
        }
        "read" => {
            let (mut opts, mut json) = (ReadOptions::default(), false);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--since" => opts.since = Some(it.next().context("--since needs a number")?.parse()?),
                    "--limit" => opts.limit = Some(it.next().context("--limit needs a number")?.parse()?),
                    "--priority" => opts.priority_only = true,
                    "--mine" => opts.card = caller,
                    "--json" => json = true,
                    other => bail!("chat read: unknown option {other}"),
                }
            }
            let list = read(conn, &opts)?;
            if json {
                let ui: Vec<_> = list.iter().map(|m| m.to_ui(cards)).collect();
                return Ok((serde_json::to_string(&ui)?, Vec::new()));
            }
            let lines: Vec<String> = list
                .iter()
                .map(|m| {
                    let from = from_title(cards, m.sender_task);
                    let to = if m.channel == CHANNEL_ALL { "all".to_string() } else { m.channel.trim_start_matches("cards:").to_string() };
                    format!("#{} {} -> {}{}: {}", m.id, from, to, if m.priority { " [priority]" } else { "" }, m.body)
                })
                .collect();
            Ok((if lines.is_empty() { "No chat messages.".to_string() } else { lines.join("\n") }, Vec::new()))
        }
        other => bail!("chat: unknown command {other}; use post or read"),
    }
}
