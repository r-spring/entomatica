//! Fast ranked Done-card search index (F181), backed by SQLite FTS5 when compiled into
//! `rusqlite` (`bundled`), with an automatic SQLite BM25 inverted-index fallback so zero extra
//! crates are needed.
//!
//! Adapted in ranking rules and schema concepts from `src/card-index.ts`
//! (r-spring/entomatical `development/entomatica` at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
//! GNU GPL version 3 by its LICENSE file).
//! Changed: stored directly inside the board's SQLite database rather than flat JSONL files, uses
//! SQLite FTS5 (with an automatic SQLite BM25 inverted-index fallback), indexes title, prompt,
//! follow-up turns, session replies, touched file paths, and extracted reference IDs, and keeps
//! lightweight tombstones (`deleted = 1`) when a task is deleted or pruned so Done-card search
//! remains fast and ranked after cleanup.
//!
//! Self-contained (no `crate::` imports) so integration tests can include it directly by path.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const CAP_TITLE: usize = 200;
const CAP_PROMPT: usize = 4_000;
const CAP_TURNS: usize = 2_000;
const CAP_REPLIES: usize = 1_500;
const CAP_FILES: usize = 80;
const CAP_IDS: usize = 40;

const WEIGHT_TITLE: f64 = 3.0;
const WEIGHT_FILES: f64 = 2.0;
const WEIGHT_PROMPT: f64 = 1.0;
const WEIGHT_TURNS: f64 = 1.0;
const WEIGHT_REPLIES: f64 = 1.0;
const BONUS_TITLE_MATCH: f64 = 1.0;
const WEIGHT_REF: f64 = 4.0;
const WEIGHT_FILE_EXACT: f64 = 2.0;
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

const STOP_WORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at",
    "be", "because", "been", "before", "being", "both", "but", "by", "can", "could", "did", "do",
    "does", "done", "each", "few", "for", "from", "get", "had", "has", "have", "he", "her", "here",
    "him", "his", "how", "if", "in", "into", "is", "it", "its", "just", "kind", "let", "like",
    "make", "maybe", "me", "more", "most", "much", "my", "need", "no", "not", "now", "of", "off",
    "ok", "okay", "on", "once", "only", "or", "other", "our", "out", "over", "own", "please",
    "same", "she", "should", "so", "some", "still", "such", "than", "that", "the", "their", "them",
    "then", "there", "these", "they", "thing", "things", "this", "those", "to", "too", "uh", "um",
    "under", "until", "up", "us", "use", "very", "want", "was", "we", "were", "what", "when",
    "where", "which", "while", "who", "why", "will", "with", "would", "yeah", "yes", "you", "your",
];

/// Which SQLite indexing backend is active on this connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// Native SQLite FTS5 virtual table + calibrated BM25 ranking.
    Fts5,
    /// Pure-Rust BM25 inverted index stored in standard SQLite tables.
    InvertedBm25,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Fts5 => "fts5",
            Backend::InvertedBm25 => "inverted_bm25",
        }
    }
}

/// One Done task (or tombstone of a deleted Done task) to index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneCardDoc {
    pub task_id: u32,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub turns: Vec<String>,
    #[serde(default)]
    pub replies: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default = "default_outcome")]
    pub outcome: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub done_at: i64,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub deleted_at: Option<i64>,
}

fn default_outcome() -> String {
    "done".to_owned()
}

/// Query knobs for [`search`].
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOptions {
    pub limit: usize,
    pub files: Vec<String>,
    pub exclude: Option<u32>,
    pub include_deleted: bool,
    pub near: f64,
    pub floor: f64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 10,
            files: Vec::new(),
            exclude: None,
            include_deleted: true,
            near: 0.5,
            floor: 0.0,
        }
    }
}

/// One ranked match from [`search`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub task_id: u32,
    pub title: String,
    pub outcome: String,
    pub done_at: i64,
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub files: Vec<String>,
    pub ids: Vec<String>,
    pub matched_words: Vec<String>,
    pub matched_ids: Vec<String>,
    pub matched_files: Vec<String>,
    pub snippet: String,
    pub score: f64,
    pub stamp: String,
}

/// Counts returned by [`sync_from_board_tables`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCounts {
    pub indexed: usize,
    pub tombstoned: usize,
    pub total: usize,
}

/// Measure at runtime whether SQLite FTS5 is compiled into this connection.
pub fn fts5_available(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_compile_options WHERE compile_options = 'ENABLE_FTS5')",
        [],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// Ensure the Done-card index tables exist, choosing FTS5 when compiled in and falling back to
/// the SQLite BM25 inverted-index tables otherwise.
pub fn ensure_schema(conn: &Connection) -> Result<Backend> {
    let backend = if fts5_available(conn) {
        Backend::Fts5
    } else {
        Backend::InvertedBm25
    };
    ensure_schema_with_backend(conn, backend)
}

/// Ensure the schema for a specific backend. Returns an error if `Backend::Fts5` is explicitly
/// requested on a SQLite build without FTS5.
pub fn ensure_schema_with_backend(conn: &Connection, backend: Backend) -> Result<Backend> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS done_index (
            task_id INTEGER PRIMARY KEY,
            title TEXT NOT NULL,
            prompt TEXT NOT NULL DEFAULT '',
            turns TEXT NOT NULL DEFAULT '',
            replies TEXT NOT NULL DEFAULT '',
            files_json TEXT NOT NULL DEFAULT '[]',
            ids_json TEXT NOT NULL DEFAULT '[]',
            outcome TEXT NOT NULL DEFAULT 'done',
            provider TEXT NOT NULL DEFAULT '',
            commit_sha TEXT NOT NULL DEFAULT '',
            done_at INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0,
            deleted_at INTEGER,
            stamp TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS done_index_done_at ON done_index(done_at DESC, task_id DESC);",
    )
    .context("creating done_index table")?;

    match backend {
        Backend::Fts5 => {
            conn.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS done_index_fts USING fts5(
                    title,
                    files,
                    prompt,
                    turns,
                    replies,
                    ids,
                    tokenize = 'unicode61 remove_diacritics 2'
                );",
            )
            .context("creating done_index_fts virtual table")?;
        }
        Backend::InvertedBm25 => {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS done_index_postings (
                    term TEXT NOT NULL,
                    task_id INTEGER NOT NULL,
                    field TEXT NOT NULL,
                    tf REAL NOT NULL,
                    PRIMARY KEY (term, task_id, field)
                ) WITHOUT ROWID;
                CREATE INDEX IF NOT EXISTS done_index_postings_task ON done_index_postings(task_id);
                CREATE TABLE IF NOT EXISTS done_index_stats (
                    task_id INTEGER PRIMARY KEY,
                    doc_len REAL NOT NULL DEFAULT 0.0
                );",
            )
            .context("creating done_index_postings tables")?;
        }
    }
    Ok(backend)
}

fn clip(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn is_stop_word(w: &str) -> bool {
    STOP_WORDS.binary_search(&w).is_ok()
}

/// Light English stemmer matching `src/card-index.ts`.
pub fn stem(word: &str) -> String {
    if word.bytes().all(|b| b.is_ascii_digit()) {
        return word.to_owned();
    }
    let mut w = word.to_owned();
    if w.len() > 5 && w.ends_with("ing") {
        w.truncate(w.len() - 3);
    } else if w.len() > 4 && w.ends_with("ed") {
        w.truncate(w.len() - 2);
    } else if w.len() > 4
        && (w.ends_with("ses")
            || w.ends_with("xes")
            || w.ends_with("zes")
            || w.ends_with("ches")
            || w.ends_with("shes"))
    {
        w.truncate(w.len() - 2);
    } else if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
        w.truncate(w.len() - 1);
    }
    if w.len() > 4 && w.ends_with('e') {
        w.truncate(w.len() - 1);
    }
    w
}

/// Split text into `(stemmed, original_lower)` pairs, splitting camelCase and path segments and
/// dropping single characters and common stop/dictation filler words.
pub fn tokenize(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut raw = String::new();
    let flush = |raw: &mut String, out: &mut Vec<(String, String)>| {
        if raw.is_empty() {
            return;
        }
        let parts = split_camel(raw);
        let emit = |piece: &str, out: &mut Vec<(String, String)>| {
            let lower = piece.to_ascii_lowercase();
            if lower.len() > 1 && !is_stop_word(&lower) {
                out.push((stem(&lower), lower));
            }
        };
        if parts.len() > 1 {
            emit(raw, out);
        }
        for part in parts {
            emit(&part, out);
        }
        raw.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            raw.push(ch);
        } else {
            flush(&mut raw, &mut out);
        }
    }
    flush(&mut raw, &mut out);
    out
}

fn split_camel(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower_or_digit = false;
    for ch in raw.chars() {
        if prev_lower_or_digit && ch.is_ascii_uppercase() && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
        prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Extract structured feature/issue references shaped like `F181`, `FR-05`, `UI-019`.
pub fn refs_in(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_uppercase() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            let mut letters = 0;
            while i < bytes.len() && bytes[i].is_ascii_uppercase() && letters < 5 {
                i += 1;
                letters += 1;
            }
            if i < bytes.len() && bytes[i] == b'-' {
                i += 1;
            }
            let d_start = i;
            let mut digits = 0;
            while i < bytes.len() && bytes[i].is_ascii_digit() && digits < 4 {
                i += 1;
                digits += 1;
            }
            let boundary_ok = i == bytes.len() || !bytes[i].is_ascii_alphanumeric();
            if letters >= 1 && digits >= 1 && boundary_ok && d_start > start {
                let candidate = &text[start..i];
                if seen.insert(candidate.to_owned()) {
                    out.push(candidate.to_owned());
                    if out.len() >= CAP_IDS {
                        break;
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Extract explicit `#42` task ID mentions from a query.
fn task_ids_in_query(query: &str) -> HashSet<u32> {
    let mut out = HashSet::new();
    let bytes = query.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i > start && (i == bytes.len() || !bytes[i].is_ascii_alphanumeric()) {
                if let Ok(id) = query[start..i].parse::<u32>() {
                    out.insert(id);
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// Deterministic 16-hex-character FNV-1a stamp over the indexed content (matching `src/recall.rs`).
pub fn compute_stamp(
    task_id: u32,
    title: &str,
    prompt: &str,
    turns: &str,
    replies: &str,
    files: &[String],
    outcome: &str,
) -> String {
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |s: &str| {
        for b in s.bytes() {
            sum ^= u64::from(b);
            sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
        }
        sum ^= 0x1f;
        sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
    };
    feed(&task_id.to_string());
    feed(title);
    feed(prompt);
    feed(turns);
    feed(replies);
    feed(outcome);
    for f in files {
        feed(f);
    }
    format!("{sum:016x}")
}

fn normalized_files(files: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in files {
        let p = raw.trim().replace('\\', "/");
        if p.is_empty() || p.len() > 260 {
            continue;
        }
        if seen.insert(p.clone()) {
            out.push(p);
            if out.len() >= CAP_FILES {
                break;
            }
        }
    }
    out
}

fn join_stems(text: &str) -> String {
    tokenize(text)
        .into_iter()
        .map(|(s, _)| s)
        .collect::<Vec<_>>()
        .join(" ")
}

struct PreparedDoc {
    title: String,
    prompt: String,
    turns_joined: String,
    replies_joined: String,
    files: Vec<String>,
    outcome: String,
    provider: String,
    commit_sha: String,
    stamp: String,
}

fn prepare_doc(doc: &DoneCardDoc) -> PreparedDoc {
    let title = clip(&doc.title, CAP_TITLE);
    let prompt = clip(&doc.prompt, CAP_PROMPT);
    let turns_joined = clip(&doc.turns.join("\n"), CAP_TURNS);
    let replies_joined = clip(&doc.replies.join("\n"), CAP_REPLIES);
    let files = normalized_files(&doc.files);
    let outcome = if doc.outcome.trim().is_empty() {
        "done".to_owned()
    } else {
        doc.outcome.trim().to_owned()
    };
    let provider = doc.provider.trim().to_owned();
    let commit_sha = doc.commit_sha.as_deref().unwrap_or("").trim().to_owned();
    let stamp = compute_stamp(
        doc.task_id,
        &title,
        &prompt,
        &turns_joined,
        &replies_joined,
        &files,
        &outcome,
    );
    PreparedDoc {
        title,
        prompt,
        turns_joined,
        replies_joined,
        files,
        outcome,
        provider,
        commit_sha,
        stamp,
    }
}

/// Index (or re-index) one Done card (or tombstone) into the SQLite index. Returns its 16-hex
/// reference stamp.
pub fn index_card(conn: &Connection, doc: &DoneCardDoc, backend: Backend) -> Result<String> {
    let prepared = prepare_doc(doc);
    index_prepared_card(conn, doc, &prepared, backend)
}

fn index_prepared_card(
    conn: &Connection,
    doc: &DoneCardDoc,
    prepared: &PreparedDoc,
    backend: Backend,
) -> Result<String> {
    let PreparedDoc {
        title,
        prompt,
        turns_joined,
        replies_joined,
        files,
        outcome,
        provider,
        commit_sha,
        stamp,
    } = prepared;
    let ids = refs_in(&format!("{title}\n{prompt}\n{turns_joined}\n{replies_joined}"));
    let files_json = serde_json::to_string(files)?;
    let ids_json = serde_json::to_string(&ids)?;

    conn.execute(
        "INSERT INTO done_index (
            task_id, title, prompt, turns, replies, files_json, ids_json,
            outcome, provider, commit_sha, done_at, deleted, deleted_at, stamp
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
        ON CONFLICT(task_id) DO UPDATE SET
            title = excluded.title,
            prompt = excluded.prompt,
            turns = excluded.turns,
            replies = excluded.replies,
            files_json = excluded.files_json,
            ids_json = excluded.ids_json,
            outcome = excluded.outcome,
            provider = excluded.provider,
            commit_sha = excluded.commit_sha,
            done_at = excluded.done_at,
            deleted = excluded.deleted,
            deleted_at = excluded.deleted_at,
            stamp = excluded.stamp",
        params![
            doc.task_id,
            title,
            prompt,
            turns_joined,
            replies_joined,
            files_json,
            ids_json,
            outcome,
            provider,
            commit_sha,
            doc.done_at,
            if doc.deleted { 1i64 } else { 0i64 },
            doc.deleted_at,
            stamp,
        ],
    )
    .context("upserting done_index row")?;

    let files_text = files.join(" ");
    let ids_text = ids.join(" ");

    match backend {
        Backend::Fts5 => {
            conn.execute("DELETE FROM done_index_fts WHERE rowid = ?1", params![doc.task_id])?;
            conn.execute(
                "INSERT INTO done_index_fts (rowid, title, files, prompt, turns, replies, ids)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    doc.task_id,
                    join_stems(&title),
                    join_stems(&files_text),
                    join_stems(&prompt),
                    join_stems(&turns_joined),
                    join_stems(&replies_joined),
                    ids_text.to_ascii_lowercase(),
                ],
            )
            .context("updating done_index_fts row")?;
        }
        Backend::InvertedBm25 => {
            conn.execute("DELETE FROM done_index_postings WHERE task_id = ?1", params![doc.task_id])?;
            let mut counts: HashMap<(String, &'static str), f64> = HashMap::new();
            let mut doc_len = 0.0_f64;

            let mut add_field = |text: &str, field: &'static str, weight: f64, lengthy: bool| {
                for (st, _) in tokenize(text) {
                    *counts.entry((st, field)).or_insert(0.0) += weight;
                    if lengthy {
                        doc_len += weight;
                    }
                }
            };
            add_field(&title, "title", WEIGHT_TITLE, true);
            add_field(&files_text, "files", WEIGHT_FILES, false);
            add_field(&prompt, "prompt", WEIGHT_PROMPT, true);
            add_field(&turns_joined, "turns", WEIGHT_TURNS, true);
            add_field(&replies_joined, "replies", WEIGHT_REPLIES, true);

            let mut stmt = conn.prepare_cached(
                "INSERT INTO done_index_postings (term, task_id, field, tf) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for ((term, field), tf) in counts {
                stmt.execute(params![term, doc.task_id, field, tf])?;
            }
            conn.execute(
                "INSERT INTO done_index_stats (task_id, doc_len) VALUES (?1, ?2)
                 ON CONFLICT(task_id) DO UPDATE SET doc_len = excluded.doc_len",
                params![doc.task_id, doc_len],
            )?;
        }
    }

    Ok(stamp.clone())
}

/// Convert an already-indexed Done card into a lightweight tombstone (`deleted = 1`) so its
/// searchable summary survives `delete ID` or `prune`. Returns `true` if a row existed.
pub fn mark_deleted(conn: &Connection, task_id: u32, deleted_at: i64) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE done_index SET deleted = 1, deleted_at = COALESCE(deleted_at, ?2) WHERE task_id = ?1",
        params![task_id, deleted_at],
    )?;
    Ok(changed > 0)
}

/// Snapshot a Done task directly as a lightweight tombstone (for calling right before deleting a
/// task that has not been indexed yet).
pub fn record_tombstone(
    conn: &Connection,
    doc: &DoneCardDoc,
    deleted_at: i64,
    backend: Backend,
) -> Result<String> {
    let mut tomb = doc.clone();
    tomb.deleted = true;
    tomb.deleted_at = Some(deleted_at);
    index_card(conn, &tomb, backend)
}

/// Backfill and synchronize `done_index` from the standard Entomatica board tables (`tasks`,
/// `turns`, `events`, `facts`) in the same SQLite connection. Any previously indexed task that no
/// longer exists in `tasks` is preserved and marked as a tombstone (`deleted = 1`).
pub fn sync_from_board_tables(
    conn: &Connection,
    now_secs: i64,
    backend: Backend,
) -> Result<SyncCounts> {
    let in_tx = !conn.is_autocommit();
    if in_tx {
        conn.execute_batch("SAVEPOINT done_index_sync")?;
    } else {
        conn.execute_batch("BEGIN IMMEDIATE")?;
    }
    match sync_from_board_tables_inner(conn, now_secs, backend) {
        Ok(counts) => {
            if in_tx {
                conn.execute_batch("RELEASE SAVEPOINT done_index_sync")?;
            } else {
                conn.execute_batch("COMMIT")?;
            }
            Ok(counts)
        }
        Err(err) => {
            let _ = if in_tx {
                conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT done_index_sync; RELEASE SAVEPOINT done_index_sync;",
                )
            } else {
                conn.execute_batch("ROLLBACK")
            };
            Err(err)
        }
    }
}

fn sync_from_board_tables_inner(
    conn: &Connection,
    now_secs: i64,
    backend: Backend,
) -> Result<SyncCounts> {
    let mut counts = SyncCounts::default();

    let has_tasks: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tasks')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has_tasks {
        return Ok(counts);
    }

    let has_turns: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='turns')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let has_events: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='events')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let has_facts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='facts')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);

    // Preload stored stamps and deleted flags so unchanged rows are skipped.
    let mut existing_meta: HashMap<u32, (String, i64)> = HashMap::new();
    {
        let mut mstmt = conn.prepare("SELECT task_id, stamp, deleted FROM done_index")?;
        let mrows = mstmt.query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in mrows {
            let (tid, stamp, deleted) = row?;
            existing_meta.insert(tid, (stamp, deleted));
        }
    }

    // Fetch all done tasks.
    let mut stmt = conn.prepare(
        "SELECT id, title, prompt, provider, updated FROM tasks WHERE state = 'done' ORDER BY id",
    )?;
    let done_rows: Vec<(u32, String, String, String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let mut live_ids = HashSet::new();
    {
        let mut all_stmt = conn.prepare("SELECT id FROM tasks")?;
        let ids = all_stmt.query_map([], |r| r.get::<_, u32>(0))?;
        for id in ids {
            live_ids.insert(id?);
        }
    }

    for (id, title, prompt, provider, updated) in done_rows {
        let mut turns = Vec::new();
        let mut replies = Vec::new();
        if has_turns {
            let mut tstmt = conn.prepare(
                "SELECT prompt, reply FROM turns WHERE task = ?1 ORDER BY id ASC",
            )?;
            let trows = tstmt.query_map(params![id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in trows {
                let (tp, tr) = row?;
                if !tp.trim().is_empty() && tp.trim() != prompt.trim() {
                    turns.push(tp);
                }
                if !tr.trim().is_empty() {
                    replies.push(tr);
                }
            }
        }

        let mut files = Vec::new();
        if has_facts {
            if let Some(raw) = conn
                .query_row(
                    "SELECT value FROM facts WHERE task = ?1 AND key = 'activity'",
                    params![id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(arr) = v.get("files").and_then(|f| f.as_array()) {
                        for item in arr {
                            if let Some(path) = item.as_str() {
                                files.push(path.to_owned());
                            }
                        }
                    }
                }
            }
        }

        let mut outcome = "done".to_owned();
        let mut commit_sha = None;
        if has_events {
            let mut estmt = conn.prepare(
                "SELECT kind, data FROM events WHERE task = ?1 AND kind IN ('finish','merge','discard') ORDER BY id DESC",
            )?;
            let erows: Vec<(String, String)> = estmt
                .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if let Some((_, data)) = erows
                .iter()
                .find(|(k, d)| (k == "finish" || k == "merge") && d.contains(" into "))
            {
                outcome = "merged".to_owned();
                commit_sha = data
                    .rsplit_once(" at ")
                    .map(|(_, rest)| {
                        rest.chars()
                            .take_while(char::is_ascii_hexdigit)
                            .collect::<String>()
                    })
                    .filter(|s| !s.is_empty());
            } else if erows.iter().any(|(k, _)| k == "discard") {
                outcome = "discarded".to_owned();
            }
        }

        let doc = DoneCardDoc {
            task_id: id,
            title,
            prompt,
            turns,
            replies,
            files,
            outcome,
            provider,
            commit_sha,
            done_at: updated,
            deleted: false,
            deleted_at: None,
        };
        let prepared = prepare_doc(&doc);
        if matches!(existing_meta.get(&id), Some((s, 0)) if s == &prepared.stamp) {
            continue;
        }
        index_prepared_card(conn, &doc, &prepared, backend)?;
        counts.indexed += 1;
    }

    // Mark indexed rows whose tasks have been deleted as tombstones without dropping them.
    for (id, (_, deleted)) in existing_meta {
        if deleted == 0 && !live_ids.contains(&id) {
            if mark_deleted(conn, id, now_secs)? {
                counts.tombstoned += 1;
            }
        }
    }

    counts.total = conn.query_row("SELECT COUNT(*) FROM done_index", [], |r| r.get::<_, usize>(0))?;
    Ok(counts)
}

#[derive(Clone)]
struct StoredRow {
    task_id: u32,
    title: String,
    prompt: String,
    turns: String,
    replies: String,
    files: Vec<String>,
    ids: Vec<String>,
    outcome: String,
    provider: String,
    commit_sha: Option<String>,
    done_at: i64,
    deleted: bool,
    deleted_at: Option<i64>,
    stamp: String,
}

fn load_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRow> {
    let files_json: String = r.get(5)?;
    let ids_json: String = r.get(6)?;
    let commit_raw: String = r.get(9)?;
    let deleted_int: i64 = r.get(11)?;
    Ok(StoredRow {
        task_id: r.get(0)?,
        title: r.get(1)?,
        prompt: r.get(2)?,
        turns: r.get(3)?,
        replies: r.get(4)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        ids: serde_json::from_str(&ids_json).unwrap_or_default(),
        outcome: r.get(7)?,
        provider: r.get(8)?,
        commit_sha: if commit_raw.is_empty() { None } else { Some(commit_raw) },
        done_at: r.get(10)?,
        deleted: deleted_int != 0,
        deleted_at: r.get(12)?,
        stamp: r.get(13)?,
    })
}

fn fetch_rows_by_ids(conn: &Connection, ids: &[u32], include_deleted: bool) -> Result<Vec<StoredRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let del_clause = if include_deleted { "" } else { " AND deleted = 0" };
    let sql = format!(
        "SELECT task_id, title, prompt, turns, replies, files_json, ids_json,
                outcome, provider, commit_sha, done_at, deleted, deleted_at, stamp
         FROM done_index WHERE task_id IN ({placeholders}){del_clause}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(ids.iter()), load_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn idf(n: usize, df: usize) -> f64 {
    if n == 0 || df == 0 {
        return 0.0;
    }
    let nf = n as f64;
    let dff = df as f64;
    (1.0 + (nf - dff + 0.5) / (dff + 0.5)).ln()
}

fn build_snippet(row: &StoredRow, matched_words: &[String], matched_ids: &[String]) -> String {
    let needles: Vec<String> = matched_ids
        .iter()
        .chain(matched_words.iter())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    for hay in [&row.title, &row.replies, &row.prompt, &row.turns] {
        for line in hay.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if needles.iter().any(|needle| lower.contains(needle)) {
                return clip(trimmed, 180);
            }
        }
    }
    let stem_needles: HashSet<String> = matched_words
        .iter()
        .flat_map(|w| tokenize(w).into_iter().map(|(s, _)| s))
        .collect();
    if !stem_needles.is_empty() {
        for hay in [&row.title, &row.replies, &row.prompt, &row.turns] {
            for line in hay.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if tokenize(trimmed)
                    .into_iter()
                    .any(|(s, _)| stem_needles.contains(&s))
                {
                    return clip(trimmed, 180);
                }
            }
        }
    }
    clip(&row.title, 180)
}

/// Ranked Done-card search using FTS5 (when active) or the SQLite BM25 inverted index.
pub fn search(
    conn: &Connection,
    query: &str,
    opts: &SearchOptions,
    backend: Backend,
) -> Result<Vec<SearchHit>> {
    let total_docs: usize = if opts.include_deleted {
        conn.query_row("SELECT COUNT(*) FROM done_index", [], |r| r.get(0))?
    } else {
        conn.query_row("SELECT COUNT(*) FROM done_index WHERE deleted = 0", [], |r| r.get(0))?
    };
    if total_docs == 0 || opts.limit == 0 {
        return Ok(Vec::new());
    }

    let asked_pairs = tokenize(query);
    let mut written: BTreeMap<String, String> = BTreeMap::new();
    for (st, raw) in &asked_pairs {
        written.entry(st.clone()).or_insert_with(|| raw.clone());
    }
    let mut adjacent_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for win in asked_pairs.windows(2) {
        if win[0].0 != win[1].0 {
            adjacent_pairs.insert((win[0].0.clone(), win[1].0.clone()));
        }
    }
    let query_refs = refs_in(query);
    let named_ids = task_ids_in_query(query);
    let query_files: Vec<String> = normalized_files(&opts.files);

    if written.is_empty() && query_refs.is_empty() && named_ids.is_empty() && query_files.is_empty()
    {
        return Ok(Vec::new());
    }

    // 1. Fast candidate retrieval from the SQLite index (FTS5 or inverted postings) + exact IDs/refs/files.
    let mut candidate_ids: BTreeSet<u32> = BTreeSet::new();
    let mut fts_scores: HashMap<u32, f64> = HashMap::new();

    match backend {
        Backend::Fts5 => {
            let mut fts_terms: Vec<String> = written
                .keys()
                .map(|t| format!("\"{}\"", t.replace('"', "")))
                .collect();
            for r in &query_refs {
                fts_terms.push(format!("\"{}\"", r.to_ascii_lowercase().replace('"', "")));
            }
            if !fts_terms.is_empty() {
                let match_expr = fts_terms.join(" OR ");
                // Retrieve a generous candidate pool from FTS5 sorted by native SQLite BM25,
                // filtering deleted rows inside the LIMIT query so tombstones cannot hide live hits.
                let pool_limit = (opts.limit.saturating_mul(10)).clamp(50, 500) as i64;
                let include_del = if opts.include_deleted { 1i64 } else { 0i64 };
                let mut stmt = conn.prepare(
                    "SELECT done_index_fts.rowid, bm25(done_index_fts, 3.0, 2.0, 1.0, 1.0, 1.0, 4.0) AS rank
                     FROM done_index_fts
                     JOIN done_index d ON d.task_id = done_index_fts.rowid
                     WHERE done_index_fts MATCH ?1
                       AND (?3 = 1 OR d.deleted = 0)
                     ORDER BY rank ASC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![match_expr, pool_limit, include_del], |r| {
                    Ok((r.get::<_, u32>(0)?, r.get::<_, f64>(1)?))
                })?;
                for row in rows {
                    let (id, neg_bm25) = row?;
                    candidate_ids.insert(id);
                    // SQLite bm25() returns negative scores (more negative = better match).
                    fts_scores.insert(id, (-neg_bm25).max(0.0));
                }
            }
        }
        Backend::InvertedBm25 => {
            if !written.is_empty() {
                let terms: Vec<&String> = written.keys().collect();
                let placeholders = (1..=terms.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let include_del = if opts.include_deleted { 1i64 } else { 0i64 };
                let del_param_idx = terms.len() + 1;
                let sql = format!(
                    "SELECT DISTINCT p.task_id
                     FROM done_index_postings p
                     JOIN done_index d ON d.task_id = p.task_id
                     WHERE p.term IN ({placeholders})
                       AND (?{del_param_idx} = 1 OR d.deleted = 0)"
                );
                let mut args: Vec<rusqlite::types::Value> = terms
                    .iter()
                    .map(|t| rusqlite::types::Value::Text((*t).clone()))
                    .collect();
                args.push(rusqlite::types::Value::Integer(include_del));
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(args.into_iter()), |r| {
                    r.get::<_, u32>(0)
                })?;
                for id in rows {
                    candidate_ids.insert(id?);
                }
            }
        }
    }

    // Add explicit task_id mentions (#42).
    for id in &named_ids {
        candidate_ids.insert(*id);
    }

    // Add exact ref or file-path matches (light scan only when refs or --files were supplied).
    if !query_refs.is_empty() || !query_files.is_empty() {
        let del_clause = if opts.include_deleted { "" } else { " WHERE deleted = 0" };
        let sql = format!("SELECT task_id, files_json, ids_json FROM done_index{del_clause}");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, fj, ij) = row?;
            let files: Vec<String> = serde_json::from_str(&fj).unwrap_or_default();
            let ids: Vec<String> = serde_json::from_str(&ij).unwrap_or_default();
            if query_refs.iter().any(|qr| ids.iter().any(|x| x == qr))
                || query_files.iter().any(|qf| files.iter().any(|x| x == qf))
            {
                candidate_ids.insert(id);
            }
        }
    }

    if let Some(ex) = opts.exclude {
        candidate_ids.remove(&ex);
    }

    let id_vec: Vec<u32> = candidate_ids.into_iter().collect();
    let candidates = fetch_rows_by_ids(conn, &id_vec, opts.include_deleted)?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // 2. Compute exact document frequencies and calibrated BM25 + structural boosts across candidates.
    struct DocFeatures {
        row: StoredRow,
        tf: HashMap<String, f64>,
        doc_len: f64,
        title_stems: HashSet<String>,
        pairs: HashSet<(String, String)>,
        refs: HashSet<String>,
        files: HashSet<String>,
    }

    let mut stored_tf: HashMap<u32, HashMap<String, f64>> = HashMap::new();
    let mut stored_title_stems: HashMap<u32, HashSet<String>> = HashMap::new();
    let mut stored_doc_len: HashMap<u32, f64> = HashMap::new();
    if backend == Backend::InvertedBm25 {
        let cand_ids: Vec<u32> = candidates.iter().map(|r| r.task_id).collect();
        let id_ph = (1..=cand_ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let stats_sql = format!(
            "SELECT task_id, doc_len FROM done_index_stats WHERE task_id IN ({id_ph})"
        );
        let mut sstmt = conn.prepare(&stats_sql)?;
        let srows = sstmt.query_map(rusqlite::params_from_iter(cand_ids.iter()), |r| {
            Ok((r.get::<_, u32>(0)?, r.get::<_, f64>(1)?))
        })?;
        for row in srows {
            let (tid, len) = row?;
            stored_doc_len.insert(tid, len);
        }

        if !written.is_empty() {
            let terms: Vec<&String> = written.keys().collect();
            let term_ph = (1..=terms.len())
                .map(|i| format!("?{}", cand_ids.len() + i))
                .collect::<Vec<_>>()
                .join(",");
            let post_sql = format!(
                "SELECT task_id, term, field, tf FROM done_index_postings
                 WHERE task_id IN ({id_ph}) AND term IN ({term_ph})"
            );
            let mut args: Vec<rusqlite::types::Value> = cand_ids
                .iter()
                .map(|id| rusqlite::types::Value::Integer(i64::from(*id)))
                .collect();
            for t in &terms {
                args.push(rusqlite::types::Value::Text((*t).clone()));
            }
            let mut pstmt = conn.prepare(&post_sql)?;
            let prows = pstmt.query_map(rusqlite::params_from_iter(args.into_iter()), |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            })?;
            for row in prows {
                let (tid, term, field, tf_val) = row?;
                *stored_tf
                    .entry(tid)
                    .or_default()
                    .entry(term.clone())
                    .or_insert(0.0) += tf_val;
                if field == "title" {
                    stored_title_stems.entry(tid).or_default().insert(term);
                }
            }
        }
    }

    let mut docs = Vec::with_capacity(candidates.len());
    for row in candidates {
        let (tf, doc_len, title_stems, pairs) = if backend == Backend::InvertedBm25 {
            let mut pairs = HashSet::new();
            if !adjacent_pairs.is_empty() {
                for text in [&row.title, &row.prompt] {
                    let stems: Vec<String> = tokenize(text).into_iter().map(|(s, _)| s).collect();
                    for win in stems.windows(2) {
                        let pair = (win[0].clone(), win[1].clone());
                        if adjacent_pairs.contains(&pair) {
                            pairs.insert(pair);
                        }
                    }
                }
            }
            (
                stored_tf.remove(&row.task_id).unwrap_or_default(),
                stored_doc_len.get(&row.task_id).copied().unwrap_or(0.0),
                stored_title_stems.remove(&row.task_id).unwrap_or_default(),
                pairs,
            )
        } else {
            let mut tf: HashMap<String, f64> = HashMap::new();
            let mut doc_len = 0.0_f64;
            let mut pairs = HashSet::new();
            let mut title_stems = HashSet::new();

            let mut ingest =
                |text: &str, weight: f64, lengthy: bool, record_pairs: bool, is_title: bool| {
                    let stems: Vec<String> = tokenize(text).into_iter().map(|(s, _)| s).collect();
                    for (idx, st) in stems.iter().enumerate() {
                        *tf.entry(st.clone()).or_insert(0.0) += weight;
                        if lengthy {
                            doc_len += weight;
                        }
                        if is_title {
                            title_stems.insert(st.clone());
                        }
                        if record_pairs && idx > 0 {
                            let pair = (stems[idx - 1].clone(), st.clone());
                            if adjacent_pairs.contains(&pair) {
                                pairs.insert(pair);
                            }
                        }
                    }
                };

            ingest(&row.title, WEIGHT_TITLE, true, true, true);
            ingest(&row.files.join(" "), WEIGHT_FILES, false, false, false);
            ingest(&row.prompt, WEIGHT_PROMPT, true, true, false);
            ingest(&row.turns, WEIGHT_TURNS, true, false, false);
            ingest(&row.replies, WEIGHT_REPLIES, true, false, false);
            (tf, doc_len, title_stems, pairs)
        };

        let refs: HashSet<String> = row.ids.iter().cloned().collect();
        let files: HashSet<String> = row.files.iter().cloned().collect();
        docs.push(DocFeatures {
            row,
            tf,
            doc_len,
            title_stems,
            pairs,
            refs,
            files,
        });
    }

    // Use corpus-wide average doc length when InvertedBm25 stats are present, else candidate average.
    let avg_len: f64 = if backend == Backend::InvertedBm25 {
        let avg_sql = if opts.include_deleted {
            "SELECT AVG(doc_len) FROM done_index_stats"
        } else {
            "SELECT AVG(s.doc_len) FROM done_index_stats s
             JOIN done_index d ON d.task_id = s.task_id
             WHERE d.deleted = 0"
        };
        conn.query_row(avg_sql, [], |r| r.get::<_, Option<f64>>(0))
            .ok()
            .flatten()
            .filter(|v| *v > 0.0)
            .unwrap_or(1.0)
    } else {
        let sum: f64 = docs.iter().map(|d| d.doc_len).sum();
        let avg = sum / (docs.len() as f64);
        if avg > 0.0 { avg } else { 1.0 }
    };

    let term_df: HashMap<String, usize> = written
        .keys()
        .map(|w| {
            let df = docs.iter().filter(|d| d.tf.contains_key(w)).count();
            (w.clone(), df)
        })
        .collect();
    let pair_idf: HashMap<(String, String), f64> = adjacent_pairs
        .iter()
        .map(|p| {
            let df = docs.iter().filter(|d| d.pairs.contains(p)).count();
            (p.clone(), idf(total_docs, df))
        })
        .collect();
    let ref_idf: HashMap<String, f64> = query_refs
        .iter()
        .map(|r| {
            let df = docs.iter().filter(|d| d.refs.contains(r)).count();
            (r.clone(), idf(total_docs, df))
        })
        .collect();
    let file_idf: HashMap<String, f64> = query_files
        .iter()
        .map(|f| {
            let df = docs.iter().filter(|d| d.files.contains(f)).count();
            (f.clone(), idf(total_docs, df))
        })
        .collect();

    struct RawHit {
        hit: SearchHit,
        word_score: f64,
        said_idf: f64,
        by_id: bool,
    }

    let mut raw_hits = Vec::new();
    for d in &docs {
        let mut word_score = 0.0_f64;
        let mut said_idf = 0.0_f64;
        let mut matched_words = Vec::new();

        for (st, orig) in &written {
            if let Some(&tf_val) = d.tf.get(st) {
                let df = *term_df.get(st).unwrap_or(&1);
                let term_idf = idf(total_docs, df);
                let bm25 = term_idf * (tf_val * (BM25_K1 + 1.0))
                    / (tf_val + BM25_K1 * (1.0 - BM25_B + BM25_B * d.doc_len / avg_len));
                word_score += bm25;
                if d.title_stems.contains(st) {
                    word_score += BONUS_TITLE_MATCH * term_idf;
                }
                matched_words.push(orig.clone());
                said_idf += term_idf;
            }
        }
        // Subtle bounded tie-break contribution from SQLite FTS5's own global BM25 when available.
        if let Some(&fts_bm25) = fts_scores.get(&d.row.task_id) {
            if word_score > 0.0 {
                word_score += fts_bm25.min(5.0) * 0.02;
            }
        }
        for (pair, p_idf) in &pair_idf {
            if d.pairs.contains(pair) {
                word_score += *p_idf;
            }
        }

        let mut score = word_score;
        let mut matched_ids = Vec::new();
        for (r, r_idf) in &ref_idf {
            if d.refs.contains(r) {
                score += WEIGHT_REF * *r_idf;
                matched_ids.push(r.clone());
            }
        }

        let by_id = named_ids.contains(&d.row.task_id);
        if by_id {
            score += WEIGHT_REF * idf(total_docs, 1).max(1.0);
            matched_ids.push(format!("#{}", d.row.task_id));
        }

        let mut matched_files = Vec::new();
        for (f, f_idf) in &file_idf {
            if d.files.contains(f) {
                score += WEIGHT_FILE_EXACT * *f_idf;
                matched_files.push(f.clone());
            }
        }

        if score <= 0.0 {
            continue;
        }
        let snippet = build_snippet(&d.row, &matched_words, &matched_ids);
        raw_hits.push(RawHit {
            hit: SearchHit {
                task_id: d.row.task_id,
                title: d.row.title.clone(),
                outcome: d.row.outcome.clone(),
                done_at: d.row.done_at,
                deleted: d.row.deleted,
                deleted_at: d.row.deleted_at,
                provider: d.row.provider.clone(),
                commit_sha: d.row.commit_sha.clone(),
                files: d.row.files.clone(),
                ids: d.row.ids.clone(),
                matched_words,
                matched_ids,
                matched_files,
                snippet,
                score: (score * 100.0).round() / 100.0,
                stamp: d.row.stamp.clone(),
            },
            word_score,
            said_idf,
            by_id,
        });
    }

    let best_word = raw_hits
        .iter()
        .map(|h| h.word_score)
        .fold(0.0_f64, f64::max);
    let need_words = written.len().min(2);
    let enough_idf = if total_docs <= 5 {
        idf(total_docs, total_docs).min(2.0)
    } else {
        idf(total_docs, 1).min(2.0)
    };
    let floor_score = opts.floor * idf(total_docs, 1);

    let mut kept: Vec<RawHit> = raw_hits
        .into_iter()
        .filter(|h| {
            if h.by_id || !h.hit.matched_ids.is_empty() || !h.hit.matched_files.is_empty() {
                return true;
            }
            let all_words = !written.is_empty() && h.hit.matched_words.len() >= written.len();
            (h.said_idf >= enough_idf || all_words)
                && h.hit.matched_words.len() >= need_words
                && h.word_score >= opts.near * best_word
                && h.word_score >= floor_score
        })
        .collect();

    kept.sort_by(|a, b| {
        b.by_id
            .cmp(&a.by_id)
            .then_with(|| {
                b.hit
                    .score
                    .partial_cmp(&a.hit.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.hit.done_at.cmp(&a.hit.done_at))
            .then_with(|| b.hit.task_id.cmp(&a.hit.task_id))
    });

    Ok(kept.into_iter().take(opts.limit).map(|h| h.hit).collect())
}

/// Compact human-readable rendering of Done-card search hits for the CLI.
pub fn format_hits_text(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No matching done tasks found.".to_owned();
    }
    let mut lines = Vec::new();
    for h in hits {
        let deleted_tag = if h.deleted { " [archived tombstone]" } else { "" };
        lines.push(format!(
            "#{:<4} {:<9} ({:.2}) {}{}",
            h.task_id, h.outcome, h.score, h.title, deleted_tag
        ));
        let mut reasons = Vec::new();
        if !h.matched_ids.is_empty() {
            reasons.push(format!("ids: {}", h.matched_ids.join(", ")));
        }
        if !h.matched_files.is_empty() {
            reasons.push(format!("files: {}", h.matched_files.join(", ")));
        }
        if !h.matched_words.is_empty() {
            reasons.push(format!("words: {}", h.matched_words.join(", ")));
        }
        if !reasons.is_empty() {
            lines.push(format!("      matched {}", reasons.join(" · ")));
        }
        if !h.files.is_empty() {
            let shown: Vec<&str> = h.files.iter().take(5).map(String::as_str).collect();
            let extra = h.files.len().saturating_sub(shown.len());
            let suffix = if extra > 0 {
                format!(" (+{extra} more)")
            } else {
                String::new()
            };
            lines.push(format!("      files: {}{}", shown.join(", "), suffix));
        }
    }
    lines.join("\n")
}
