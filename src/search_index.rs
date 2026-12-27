//! Fast ranked Done-card search index (F181), backed by SQLite FTS5 when compiled into
//! `rusqlite` (`bundled`), with an automatic SQLite BM25 inverted-index fallback.
//!
//! Adapted from `src/card-index.ts` (`r-spring/entomatical`, branch `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL version 3 per `LICENSE`).
//! Changed: stored directly in the board's SQLite database with SQLite FTS5 + BM25 inverted-index
//! fallback, bulk sync with early timestamp skip, corpus-wide DF, chunked SQL `IN` clauses, and
//! lightweight tombstones (`deleted = 1`).

use crate::util::{hash::fnv1a_hex, sql::table_exists, text::truncate_chars};
use anyhow::{Context, Result};
use rusqlite::{params, params_from_iter, types::Value as SqlVal, Connection, Row};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const CAP_TITLE: usize = 200;
const CAP_PROMPT: usize = 4_000;
const CAP_TURNS: usize = 2_000;
const CAP_REPLIES: usize = 1_500;
const CAP_FILES: usize = 80;
const CAP_IDS: usize = 40;
const SQL_CHUNK: usize = 500;
const SYNC_BATCH: usize = 50;
const MAX_TOMBSTONES_KEEP: usize = 5_000;
const FIELD_WEIGHTS: [(&str, f64, bool); 5] = [
    ("title", 3.0, true), ("files", 2.0, false), ("prompt", 1.0, true), ("turns", 1.0, true), ("replies", 1.0, true),
];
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend { Fts5, InvertedBm25 }

impl Backend {
    pub fn as_str(self) -> &'static str { match self { Self::Fts5 => "fts5", Self::InvertedBm25 => "inverted_bm25" } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneCardDoc {
    pub task_id: u32, pub title: String, pub prompt: String,
    #[serde(default)] pub turns: Vec<String>,
    #[serde(default)] pub replies: Vec<String>,
    #[serde(default)] pub files: Vec<String>,
    #[serde(default = "default_outcome")] pub outcome: String,
    #[serde(default)] pub provider: String,
    #[serde(default)] pub commit_sha: Option<String>,
    #[serde(default)] pub done_at: i64,
    #[serde(default)] pub deleted: bool,
    #[serde(default)] pub deleted_at: Option<i64>,
}

fn default_outcome() -> String { "done".to_owned() }

#[derive(Debug, Clone, PartialEq)]
pub struct SearchOptions {
    pub limit: usize, pub files: Vec<String>, pub exclude: Option<u32>,
    pub include_deleted: bool, pub near: f64, pub floor: f64,
}
impl Default for SearchOptions {
    fn default() -> Self { Self { limit: 10, files: Vec::new(), exclude: None, include_deleted: true, near: 0.5, floor: 0.0 } }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub task_id: u32, pub title: String, pub outcome: String, pub done_at: i64, pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub deleted_at: Option<i64>,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub commit_sha: Option<String>,
    pub files: Vec<String>, pub ids: Vec<String>,
    pub matched_words: Vec<String>, pub matched_ids: Vec<String>, pub matched_files: Vec<String>,
    pub snippet: String, pub score: f64, pub stamp: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCounts { pub indexed: usize, pub tombstoned: usize, pub total: usize }

pub fn fts5_available(conn: &Connection) -> bool {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_compile_options WHERE compile_options = 'ENABLE_FTS5')", [], |r| r.get(0)).unwrap_or(false)
}

pub fn ensure_schema(conn: &Connection) -> Result<Backend> {
    ensure_schema_with_backend(conn, if fts5_available(conn) { Backend::Fts5 } else { Backend::InvertedBm25 })
}

pub fn ensure_schema_with_backend(conn: &Connection, backend: Backend) -> Result<Backend> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS done_index (
            task_id INTEGER PRIMARY KEY, title TEXT NOT NULL, prompt TEXT NOT NULL DEFAULT '',
            turns TEXT NOT NULL DEFAULT '', replies TEXT NOT NULL DEFAULT '',
            files_json TEXT NOT NULL DEFAULT '[]', ids_json TEXT NOT NULL DEFAULT '[]',
            outcome TEXT NOT NULL DEFAULT 'done', provider TEXT NOT NULL DEFAULT '',
            commit_sha TEXT NOT NULL DEFAULT '', done_at INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0, deleted_at INTEGER, stamp TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS done_index_done_at ON done_index(done_at DESC, task_id DESC);
        CREATE TABLE IF NOT EXISTS done_index_stats (task_id INTEGER PRIMARY KEY, doc_len REAL NOT NULL DEFAULT 0.0);
        CREATE TABLE IF NOT EXISTS done_index_files (file TEXT NOT NULL, task_id INTEGER NOT NULL, PRIMARY KEY (file, task_id)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS done_index_files_task ON done_index_files(task_id);
        CREATE TABLE IF NOT EXISTS done_index_refs (ref_id TEXT NOT NULL, task_id INTEGER NOT NULL, PRIMARY KEY (ref_id, task_id)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS done_index_refs_task ON done_index_refs(task_id);",
    ).context("creating done_index table")?;
    let ddl = match backend {
        Backend::Fts5 => "CREATE VIRTUAL TABLE IF NOT EXISTS done_index_fts USING fts5(title, files, prompt, turns, replies, ids, tokenize = 'unicode61 remove_diacritics 2');",
        Backend::InvertedBm25 => "CREATE TABLE IF NOT EXISTS done_index_postings (term TEXT NOT NULL, task_id INTEGER NOT NULL, field TEXT NOT NULL, tf REAL NOT NULL, PRIMARY KEY (term, task_id, field)) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS done_index_postings_task ON done_index_postings(task_id);",
    };
    conn.execute_batch(ddl).context("creating done_index backend tables")?;
    // Backfill lookup tables once when upgrading an existing index.
    let need_files: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM done_index WHERE files_json <> '[]' AND files_json <> '' AND NOT EXISTS (SELECT 1 FROM done_index_files WHERE task_id = done_index.task_id))",
        [], |r| r.get(0),
    ).unwrap_or(false);
    if need_files {
        let rows: Vec<(u32, String)> = {
            let mut s = conn.prepare("SELECT task_id, files_json FROM done_index WHERE files_json <> '[]' AND files_json <> ''")?;
            let x = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            x
        };
        let mut ins = conn.prepare("INSERT OR IGNORE INTO done_index_files (file, task_id) VALUES (?1, ?2)")?;
        for (tid, raw) in rows { for f in parse_str_list(&raw) { ins.execute(params![f, tid])?; } }
    }
    let need_refs: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM done_index WHERE ids_json <> '[]' AND ids_json <> '' AND NOT EXISTS (SELECT 1 FROM done_index_refs WHERE task_id = done_index.task_id))",
        [], |r| r.get(0),
    ).unwrap_or(false);
    if need_refs {
        let rows: Vec<(u32, String)> = {
            let mut s = conn.prepare("SELECT task_id, ids_json FROM done_index WHERE ids_json <> '[]' AND ids_json <> ''")?;
            let x = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            x
        };
        let mut ins = conn.prepare("INSERT OR IGNORE INTO done_index_refs (ref_id, task_id) VALUES (?1, ?2)")?;
        for (tid, raw) in rows { for r in parse_str_list(&raw) { ins.execute(params![r, tid])?; } }
    }
    Ok(backend)
}

fn clip(text: &str, max: usize) -> String { truncate_chars(text.trim(), max, "…") }
fn placeholders(start: usize, count: usize) -> String { (start..start + count).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",") }
fn fts_quote(s: &str) -> String { format!("\"{}\"", s.replace('"', "")) }
fn term_args(terms: &[String], include_del: i64) -> Vec<SqlVal> {
    terms.iter().map(|t| SqlVal::Text(t.clone())).chain(std::iter::once(SqlVal::Integer(include_del))).collect()
}

pub fn stem(word: &str) -> String {
    if !word.is_ascii() || word.bytes().all(|b| b.is_ascii_digit()) { return word.to_owned(); }
    let mut w = word.to_owned();
    if w.len() > 5 && w.ends_with("ing") { w.truncate(w.len() - 3); }
    else if w.len() > 4 && w.ends_with("ed") { w.truncate(w.len() - 2); }
    else if w.len() > 4 && ["ses", "xes", "zes", "ches", "shes"].iter().any(|s| w.ends_with(s)) { w.truncate(w.len() - 2); }
    else if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { w.truncate(w.len() - 1); }
    if w.len() > 4 && w.ends_with('e') { w.truncate(w.len() - 1); }
    w
}

pub fn tokenize(text: &str) -> Vec<(String, String)> {
    let (mut out, mut raw) = (Vec::new(), String::new());
    let flush = |raw: &mut String, out: &mut Vec<(String, String)>| {
        if raw.is_empty() { return; }
        let (mut parts, mut cur, mut prev_low) = (Vec::new(), String::new(), false);
        for ch in raw.chars() {
            if prev_low && ch.is_uppercase() && !cur.is_empty() { parts.push(std::mem::take(&mut cur)); }
            cur.push(ch);
            prev_low = ch.is_lowercase() || ch.is_numeric();
        }
        if !cur.is_empty() { parts.push(cur); }
        let mut emit = |piece: &str| {
            let low = piece.to_lowercase();
            let keep = low.chars().count() > 1 && (!low.is_ascii() || STOP_WORDS.binary_search(&low.as_str()).is_err());
            if keep { out.push((stem(&low), low)); }
        };
        if parts.len() > 1 { emit(raw); }
        for part in parts { emit(&part); }
        raw.clear();
    };
    for ch in text.chars() { if ch.is_alphanumeric() { raw.push(ch); } else { flush(&mut raw, &mut out); } }
    flush(&mut raw, &mut out);
    out
}

pub fn refs_in(text: &str) -> Vec<String> {
    let (mut seen, mut out, b, mut i) = (HashSet::new(), Vec::new(), text.as_bytes(), 0);
    while i < b.len() {
        if b[i].is_ascii_uppercase() && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            let (mut letters, mut digits) = (0, 0);
            while i < b.len() && b[i].is_ascii_uppercase() && letters < 5 { i += 1; letters += 1; }
            if i < b.len() && b[i] == b'-' { i += 1; }
            let d_start = i;
            while i < b.len() && b[i].is_ascii_digit() && digits < 4 { i += 1; digits += 1; }
            if letters >= 1 && digits >= 1 && d_start > start && (i == b.len() || !b[i].is_ascii_alphanumeric()) {
                if seen.insert(text[start..i].to_owned()) { out.push(text[start..i].to_owned()); if out.len() >= CAP_IDS { break; } }
                continue;
            }
        }
        i += 1;
    }
    out
}

fn task_ids_in_query(query: &str) -> HashSet<u32> {
    let (mut out, b, mut i) = (HashSet::new(), query.as_bytes(), 0);
    while i < b.len() {
        if b[i] == b'#' {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            if i > start && (i == b.len() || !b[i].is_ascii_alphanumeric()) {
                if let Ok(id) = query[start..i].parse::<u32>() { out.insert(id); }
            }
            continue;
        }
        i += 1;
    }
    out
}

pub fn compute_stamp(task_id: u32, title: &str, prompt: &str, turns: &str, replies: &str, files: &[String], outcome: &str) -> String {
    let mut buf = Vec::new();
    let mut feed = |s: &str| { buf.extend_from_slice(s.as_bytes()); buf.push(0x1f); };
    feed(&task_id.to_string());
    for s in [title, prompt, turns, replies, outcome] { feed(s); }
    for f in files { feed(f); }
    fnv1a_hex(&buf)
}

fn normalized_files(files: &[String]) -> Vec<String> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for raw in files {
        let p = raw.trim().replace('\\', "/");
        if !p.is_empty() && p.len() <= 260 && seen.insert(p.clone()) { out.push(p); if out.len() >= CAP_FILES { break; } }
    }
    out
}

fn join_stems(text: &str) -> String { tokenize(text).into_iter().map(|(s, _)| s).collect::<Vec<_>>().join(" ") }

struct PreparedDoc {
    title: String, prompt: String, turns: String, replies: String,
    files: Vec<String>, outcome: String, provider: String, commit_sha: String, stamp: String,
}

fn prepare_doc(doc: &DoneCardDoc) -> PreparedDoc {
    let (title, prompt, turns, replies) = (clip(&doc.title, CAP_TITLE), clip(&doc.prompt, CAP_PROMPT), clip(&doc.turns.join("\n"), CAP_TURNS), clip(&doc.replies.join("\n"), CAP_REPLIES));
    let files = normalized_files(&doc.files);
    let outcome = if doc.outcome.trim().is_empty() { "done".to_owned() } else { doc.outcome.trim().to_owned() };
    let stamp = compute_stamp(doc.task_id, &title, &prompt, &turns, &replies, &files, &outcome);
    PreparedDoc { title, prompt, turns, replies, files, outcome, stamp, provider: doc.provider.trim().to_owned(), commit_sha: doc.commit_sha.as_deref().unwrap_or("").trim().to_owned() }
}

pub fn index_card(conn: &Connection, doc: &DoneCardDoc, backend: Backend) -> Result<String> { index_prepared_card(conn, doc, &prepare_doc(doc), backend) }

fn index_prepared_card(conn: &Connection, doc: &DoneCardDoc, p: &PreparedDoc, backend: Backend) -> Result<String> {
    let ids = refs_in(&format!("{}\n{}\n{}\n{}", p.title, p.prompt, p.turns, p.replies));
    conn.prepare_cached(
        "INSERT OR REPLACE INTO done_index (task_id, title, prompt, turns, replies, files_json, ids_json, outcome, provider, commit_sha, done_at, deleted, deleted_at, stamp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?.execute(params![doc.task_id, &p.title, &p.prompt, &p.turns, &p.replies, serde_json::to_string(&p.files)?,
        serde_json::to_string(&ids)?, &p.outcome, &p.provider, &p.commit_sha, doc.done_at, i64::from(doc.deleted), doc.deleted_at, &p.stamp])
    .context("upserting done_index row")?;

    let files_text = p.files.join(" ");
    conn.prepare_cached("DELETE FROM done_index_files WHERE task_id = ?1")?.execute(params![doc.task_id])?;
    if !p.files.is_empty() {
        let mut ins_f = conn.prepare_cached("INSERT OR IGNORE INTO done_index_files (file, task_id) VALUES (?1, ?2)")?;
        for f in &p.files { ins_f.execute(params![f, doc.task_id])?; }
    }
    conn.prepare_cached("DELETE FROM done_index_refs WHERE task_id = ?1")?.execute(params![doc.task_id])?;
    if !ids.is_empty() {
        let mut ins_r = conn.prepare_cached("INSERT OR IGNORE INTO done_index_refs (ref_id, task_id) VALUES (?1, ?2)")?;
        for r in &ids { ins_r.execute(params![r, doc.task_id])?; }
    }
    match backend {
        Backend::Fts5 => {
            let (t_stems, f_stems, p_stems, u_stems, r_stems) = (
                join_stems(&p.title), join_stems(&files_text), join_stems(&p.prompt), join_stems(&p.turns), join_stems(&p.replies),
            );
            let mut doc_len = 0.0;
            for (stems, &(_, w, lengthy)) in [t_stems.as_str(), f_stems.as_str(), p_stems.as_str(), u_stems.as_str(), r_stems.as_str()].into_iter().zip(&FIELD_WEIGHTS) {
                if lengthy { doc_len += w * (stems.split_ascii_whitespace().count() as f64); }
            }
            conn.prepare_cached("DELETE FROM done_index_fts WHERE rowid = ?1")?.execute(params![doc.task_id])?;
            conn.prepare_cached(
                "INSERT INTO done_index_fts (rowid, title, files, prompt, turns, replies, ids) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?.execute(params![doc.task_id, t_stems, f_stems, p_stems, u_stems, r_stems, ids.join(" ").to_ascii_lowercase()])
            .context("updating done_index_fts row")?;
            conn.prepare_cached("INSERT OR REPLACE INTO done_index_stats (task_id, doc_len) VALUES (?1, ?2)")?.execute(params![doc.task_id, doc_len])?;
        }
        Backend::InvertedBm25 => {
            conn.prepare_cached("DELETE FROM done_index_postings WHERE task_id = ?1")?.execute(params![doc.task_id])?;
            let (mut counts, mut doc_len) = (HashMap::<(String, &'static str), f64>::new(), 0.0);
            let cols = [p.title.as_str(), files_text.as_str(), p.prompt.as_str(), p.turns.as_str(), p.replies.as_str()];
            for (text, &(field, w, lengthy)) in cols.into_iter().zip(&FIELD_WEIGHTS) {
                for (st, _) in tokenize(text) { *counts.entry((st, field)).or_insert(0.0) += w; if lengthy { doc_len += w; } }
            }
            let mut stmt = conn.prepare_cached("INSERT INTO done_index_postings (term, task_id, field, tf) VALUES (?1, ?2, ?3, ?4)")?;
            for ((term, field), tf) in counts { stmt.execute(params![term, doc.task_id, field, tf])?; }
            conn.prepare_cached("INSERT OR REPLACE INTO done_index_stats (task_id, doc_len) VALUES (?1, ?2)")?.execute(params![doc.task_id, doc_len])?;
        }
    }
    Ok(p.stamp.clone())
}

pub fn mark_deleted(conn: &Connection, task_id: u32, deleted_at: i64) -> Result<bool> {
    Ok(conn.prepare_cached("UPDATE done_index SET deleted = 1, deleted_at = COALESCE(deleted_at, ?2) WHERE task_id = ?1")?.execute(params![task_id, deleted_at])? > 0)
}

/// Removes tombstoned rows (and their FTS5/postings/lookup rows) deleted before `before_secs`.
pub fn prune_tombstones(conn: &Connection, before_secs: i64, backend: Backend) -> Result<usize> {
    let ids: Vec<u32> = {
        let mut s = conn.prepare_cached("SELECT task_id FROM done_index WHERE deleted = 1 AND deleted_at IS NOT NULL AND deleted_at < ?1")?;
        let x = s.query_map(params![before_secs], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        x
    };
    purge_ids(conn, &ids, backend)?;
    Ok(ids.len())
}

fn purge_ids(conn: &Connection, ids: &[u32], backend: Backend) -> Result<()> {
    for &id in ids {
        conn.prepare_cached("DELETE FROM done_index WHERE task_id = ?1")?.execute(params![id])?;
        conn.prepare_cached("DELETE FROM done_index_stats WHERE task_id = ?1")?.execute(params![id])?;
        conn.prepare_cached("DELETE FROM done_index_files WHERE task_id = ?1")?.execute(params![id])?;
        conn.prepare_cached("DELETE FROM done_index_refs WHERE task_id = ?1")?.execute(params![id])?;
        match backend {
            Backend::Fts5 => { conn.prepare_cached("DELETE FROM done_index_fts WHERE rowid = ?1")?.execute(params![id])?; }
            Backend::InvertedBm25 => { conn.prepare_cached("DELETE FROM done_index_postings WHERE task_id = ?1")?.execute(params![id])?; }
        }
    }
    Ok(())
}

pub fn record_tombstone(conn: &Connection, doc: &DoneCardDoc, deleted_at: i64, backend: Backend) -> Result<String> {
    let mut tomb = doc.clone();
    tomb.deleted = true; tomb.deleted_at = Some(deleted_at);
    index_card(conn, &tomb, backend)
}

fn sync_needed_readonly(conn: &Connection) -> Result<Option<usize>> {
    if !table_exists(conn, "tasks").unwrap_or(false) { return Ok(Some(0)); }
    let need_index: bool = conn.prepare_cached(
        "SELECT EXISTS(
            SELECT 1 FROM tasks t LEFT JOIN done_index d ON d.task_id = t.id
            WHERE t.state = 'done' AND (d.task_id IS NULL OR d.deleted != 0 OR t.updated <= 0 OR d.done_at != t.updated)
        )",
    )?.query_row([], |r| r.get(0))?;
    if need_index { return Ok(None); }
    let need_tombstone: bool = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM done_index d WHERE d.deleted = 0 AND NOT EXISTS (SELECT 1 FROM tasks t WHERE t.id = d.task_id AND t.state = 'done'))",
    )?.query_row([], |r| r.get(0))?;
    if need_tombstone { return Ok(None); }
    let tomb_cnt: usize = conn.prepare_cached("SELECT COUNT(*) FROM done_index WHERE deleted = 1")?.query_row([], |r| r.get(0))?;
    if tomb_cnt > MAX_TOMBSTONES_KEEP { return Ok(None); }
    let total: usize = conn.prepare_cached("SELECT COUNT(*) FROM done_index")?.query_row([], |r| r.get(0))?;
    Ok(Some(total))
}

pub fn sync_from_board_tables(conn: &Connection, now_secs: i64, backend: Backend) -> Result<SyncCounts> {
    let in_tx = !conn.is_autocommit();
    if !in_tx {
        if let Some(total) = sync_needed_readonly(conn)? {
            return Ok(SyncCounts { indexed: 0, tombstoned: 0, total });
        }
    }
    conn.execute_batch(if in_tx { "SAVEPOINT done_index_sync" } else { "BEGIN IMMEDIATE" })?;
    match sync_from_board_tables_inner(conn, now_secs, backend) {
        Ok(c) => { conn.execute_batch(if in_tx { "RELEASE SAVEPOINT done_index_sync" } else { "COMMIT" })?; Ok(c) }
        Err(e) => { let _ = conn.execute_batch(if in_tx { "ROLLBACK TO SAVEPOINT done_index_sync; RELEASE SAVEPOINT done_index_sync;" } else { "ROLLBACK" }); Err(e) }
    }
}

fn load_pair_map(conn: &Connection, table: &str, ids: &[u32], sql_tpl: &str) -> Result<HashMap<u32, Vec<(String, String)>>> {
    let mut map: HashMap<u32, Vec<(String, String)>> = HashMap::new();
    if !table_exists(conn, table).unwrap_or(false) { return Ok(map); }
    for ch in ids.chunks(SQL_CHUNK) {
        let mut s = conn.prepare(&sql_tpl.replace("{ph}", &placeholders(1, ch.len())))?;
        for row in s.query_map(params_from_iter(ch), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (tid, a, b) = row?; map.entry(tid).or_default().push((a, b));
        }
    }
    Ok(map)
}

fn sync_from_board_tables_inner(conn: &Connection, now_secs: i64, backend: Backend) -> Result<SyncCounts> {
    let mut counts = SyncCounts::default();
    if !table_exists(conn, "tasks").unwrap_or(false) { return Ok(counts); }
    let existing: HashMap<u32, (String, i64, i64)> = conn.prepare_cached("SELECT task_id, stamp, deleted, done_at FROM done_index")?
        .query_map([], |r| Ok((r.get::<_, u32>(0)?, (r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))))?.collect::<rusqlite::Result<_>>()?;
    let done_rows: Vec<(u32, String, String, String, i64)> = conn.prepare_cached("SELECT id, title, prompt, provider, updated FROM tasks WHERE state = 'done' ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?;
    let has_live_existing = existing.values().any(|(_, deleted, _)| *deleted == 0);
    // Only a task that is done is among the done ones: one opened again leaves until it is done again.
    let done_ids: HashSet<u32> = if has_live_existing {
        conn.prepare_cached("SELECT id FROM tasks WHERE state = 'done'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    } else {
        HashSet::new()
    };

    let need_rows: Vec<_> = done_rows.into_iter().filter(|(id, _, _, _, upd)| !matches!(existing.get(id), Some((_, 0, d)) if *upd > 0 && *d == *upd)).collect();
    for chunk in need_rows.chunks(SYNC_BATCH) {
        let ids: Vec<u32> = chunk.iter().map(|r| r.0).collect();
        let mut turns_map = load_pair_map(conn, "turns", &ids, "SELECT task, prompt, reply FROM turns WHERE task IN ({ph}) ORDER BY task, id ASC")?;
        let mut events_map = load_pair_map(conn, "events", &ids, "SELECT task, kind, data FROM events WHERE kind IN ('finish','merge','discard') AND task IN ({ph}) ORDER BY task, id DESC")?;
        let mut files_map: HashMap<u32, Vec<String>> = HashMap::new();
        for (tid, rows) in load_pair_map(conn, "facts", &ids, "SELECT task, value, '' FROM facts WHERE key = 'activity' AND task IN ({ph})")? {
            for (raw, _) in rows {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    files_map.entry(tid).or_default().extend(v.get("files").and_then(|f| f.as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)));
                }
            }
        }
        for (id, title, prompt, provider, updated) in chunk {
            let (id, updated) = (*id, *updated);
            let (mut turns, mut replies) = (Vec::new(), Vec::new());
            for (tp, tr) in turns_map.remove(&id).unwrap_or_default() {
                if !tp.trim().is_empty() && tp.trim() != prompt.trim() { turns.push(tp); }
                if !tr.trim().is_empty() { replies.push(tr); }
            }
            let erows = events_map.remove(&id).unwrap_or_default();
            let (outcome, commit_sha) = if let Some((_, data)) = erows.iter().find(|(k, d)| (k == "finish" || k == "merge") && crate::recall::landed(d)) {
                ("merged".to_owned(), data.rsplit_once(" at ").map(|(_, r)| r.chars().take_while(char::is_ascii_hexdigit).collect::<String>()).filter(|s| !s.is_empty()))
            } else if erows.iter().any(|(k, _)| k == "discard") { ("discarded".to_owned(), None) } else { ("done".to_owned(), None) };
            let doc = DoneCardDoc {
                task_id: id, title: title.clone(), prompt: prompt.clone(), turns, replies,
                files: files_map.remove(&id).unwrap_or_default(), outcome, provider: provider.clone(),
                commit_sha, done_at: updated, deleted: false, deleted_at: None,
            };
            let prepared = prepare_doc(&doc);
            if let Some((s, 0, old_done)) = existing.get(&id) {
                if s == &prepared.stamp {
                    if updated > 0 && *old_done != updated {
                        conn.prepare_cached("UPDATE done_index SET done_at = ?2 WHERE task_id = ?1")?.execute(params![id, updated])?;
                    }
                    continue;
                }
            }
            index_prepared_card(conn, &doc, &prepared, backend)?;
            counts.indexed += 1;
        }
    }
    if has_live_existing {
        for (id, (_, deleted, _)) in existing {
            if deleted == 0 && !done_ids.contains(&id) && mark_deleted(conn, id, now_secs)? { counts.tombstoned += 1; }
        }
    }
    // Bound tombstones so FTS5/postings cannot grow unbounded on long-lived boards.
    let excess_tombs: Vec<u32> = {
        let mut s = conn.prepare_cached("SELECT task_id FROM done_index WHERE deleted = 1 ORDER BY COALESCE(deleted_at, 0) DESC, task_id DESC LIMIT -1 OFFSET ?1")?;
        let x = s.query_map(params![MAX_TOMBSTONES_KEEP as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        x
    };
    if !excess_tombs.is_empty() { purge_ids(conn, &excess_tombs, backend)?; }
    counts.total = conn.prepare_cached("SELECT COUNT(*) FROM done_index")?.query_row([], |r| r.get(0))?;
    Ok(counts)
}

#[derive(Clone)]
struct StoredRow {
    task_id: u32, title: String, prompt: String, turns: String, replies: String,
    files: Vec<String>, ids: Vec<String>, outcome: String, provider: String,
    commit_sha: Option<String>, done_at: i64, deleted: bool, deleted_at: Option<i64>, stamp: String,
}

fn parse_str_list(raw: &str) -> Vec<String> {
    if raw.is_empty() || raw == "[]" { Vec::new() } else { serde_json::from_str(raw).unwrap_or_default() }
}

fn load_row(r: &Row<'_>) -> rusqlite::Result<StoredRow> {
    let files_raw: String = r.get(5)?;
    let ids_raw: String = r.get(6)?;
    let commit_raw: String = r.get(9)?;
    Ok(StoredRow {
        task_id: r.get(0)?, title: r.get(1)?, prompt: r.get(2)?, turns: r.get(3)?, replies: r.get(4)?,
        files: parse_str_list(&files_raw), ids: parse_str_list(&ids_raw),
        outcome: r.get(7)?, provider: r.get(8)?, commit_sha: (!commit_raw.is_empty()).then_some(commit_raw),
        done_at: r.get(10)?, deleted: r.get::<_, i64>(11)? != 0, deleted_at: r.get(12)?, stamp: r.get(13)?,
    })
}

fn fetch_rows_by_ids(conn: &Connection, ids: &[u32], include_deleted: bool) -> Result<Vec<StoredRow>> {
    let del = if include_deleted { "" } else { " AND deleted = 0" };
    let mut out = Vec::with_capacity(ids.len());
    for ch in ids.chunks(SQL_CHUNK) {
        let mut s = conn.prepare(&format!(
            "SELECT task_id, title, prompt, turns, replies, files_json, ids_json, outcome, provider, commit_sha, done_at, deleted, deleted_at, stamp FROM done_index WHERE task_id IN ({}){del}",
            placeholders(1, ch.len())
        ))?;
        for row in s.query_map(params_from_iter(ch), load_row)? { out.push(row?); }
    }
    Ok(out)
}

fn idf(n: usize, df: usize) -> f64 {
    if n == 0 || df == 0 { 0.0 } else { (1.0 + (n as f64 - df as f64 + 0.5) / (df as f64 + 0.5)).ln() }
}

fn build_snippet(row: &StoredRow, matched_words: &[String], matched_ids: &[String]) -> String {
    let fields = [&row.title, &row.replies, &row.prompt, &row.turns];
    let first_match = |pred: &dyn Fn(&str) -> bool| -> Option<String> {
        fields.iter().flat_map(|h| h.lines().map(str::trim).filter(|l| !l.is_empty())).find(|l| pred(l)).map(|l| clip(l, 180))
    };
    let needles: Vec<String> = matched_ids.iter().chain(matched_words).map(|s| s.to_ascii_lowercase()).collect();
    if let Some(s) = first_match(&|l| { let low = l.to_ascii_lowercase(); needles.iter().any(|n| low.contains(n)) }) { return s; }
    let stems: HashSet<String> = matched_words.iter().flat_map(|w| tokenize(w).into_iter().map(|(s, _)| s)).collect();
    if !stems.is_empty() {
        if let Some(s) = first_match(&|l| tokenize(l).into_iter().any(|(s, _)| stems.contains(&s))) { return s; }
    }
    clip(&row.title, 180)
}

struct DocFeatures {
    row: StoredRow, tf: HashMap<String, f64>, doc_len: f64, title_stems: HashSet<String>,
    pairs: HashSet<(String, String)>, refs: HashSet<String>, files: HashSet<String>,
}

fn load_features(
    conn: &Connection, backend: Backend, candidates: Vec<StoredRow>, written: &BTreeMap<String, String>,
    terms: &[String], adj_pairs: &BTreeSet<(String, String)>,
) -> Result<Vec<DocFeatures>> {
    let cids: Vec<u32> = candidates.iter().map(|r| r.task_id).collect();
    let mut docs: Vec<DocFeatures> = candidates.into_iter().map(|row| DocFeatures {
        refs: row.ids.iter().cloned().collect(), files: row.files.iter().cloned().collect(),
        row, tf: HashMap::new(), doc_len: 0.0, title_stems: HashSet::new(), pairs: HashSet::new(),
    }).collect();
    let idx_by_id: HashMap<u32, usize> = docs.iter().enumerate().map(|(i, d)| (d.row.task_id, i)).collect();
    match backend {
        Backend::InvertedBm25 => {
            for ch in cids.chunks(SQL_CHUNK) {
                let mut s = conn.prepare(&format!("SELECT task_id, doc_len FROM done_index_stats WHERE task_id IN ({})", placeholders(1, ch.len())))?;
                for row in s.query_map(params_from_iter(ch), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, f64>(1)?)))? {
                    let (id, l) = row?;
                    if let Some(&i) = idx_by_id.get(&id) { docs[i].doc_len = l; }
                }
            }
            for tch in terms.chunks(SQL_CHUNK / 2) {
                for ich in cids.chunks(SQL_CHUNK.saturating_sub(tch.len()).max(1)) {
                    let sql = format!("SELECT task_id, term, field, tf FROM done_index_postings WHERE task_id IN ({}) AND term IN ({})",
                        placeholders(1, ich.len()), placeholders(ich.len() + 1, tch.len()));
                    let args: Vec<SqlVal> = ich.iter().map(|&id| SqlVal::Integer(i64::from(id)))
                        .chain(tch.iter().map(|t| SqlVal::Text(t.clone()))).collect();
                    let mut s = conn.prepare(&sql)?;
                    for row in s.query_map(params_from_iter(args), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?)))? {
                        let (tid, term, field, v) = row?;
                        if let Some(&i) = idx_by_id.get(&tid) {
                            *docs[i].tf.entry(term.clone()).or_insert(0.0) += v;
                            if field == "title" { docs[i].title_stems.insert(term); }
                        }
                    }
                }
            }
            if !adj_pairs.is_empty() {
                for d in &mut docs {
                    for text in [&d.row.title, &d.row.prompt] {
                        let stems: Vec<String> = tokenize(text).into_iter().map(|(s, _)| s).collect();
                        for w in stems.windows(2) { let p = (w[0].clone(), w[1].clone()); if adj_pairs.contains(&p) { d.pairs.insert(p); } }
                    }
                }
            }
        }
        Backend::Fts5 if !written.is_empty() => {
            let adj_set: HashSet<(&str, &str)> = adj_pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            for ch in cids.chunks(SQL_CHUNK) {
                let mut s = conn.prepare(&format!("SELECT rowid, title, files, prompt, turns, replies FROM done_index_fts WHERE rowid IN ({})", placeholders(1, ch.len())))?;
                let rows = s.query_map(params_from_iter(ch), |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)))?;
                for row in rows {
                    let (tid, title, files, prompt, turns, replies) = row?;
                    let Some(&i) = idx_by_id.get(&tid) else { continue; };
                    let d = &mut docs[i];
                    let cols = [title.as_str(), files.as_str(), prompt.as_str(), turns.as_str(), replies.as_str()];
                    for (idx, (col, &(_, w, lengthy))) in cols.into_iter().zip(&FIELD_WEIGHTS).enumerate() {
                        let (is_t, rec_p, mut prev) = (idx == 0, idx == 0 || idx == 2, None);
                        for tok in col.split_ascii_whitespace() {
                            if lengthy { d.doc_len += w; }
                            if written.contains_key(tok) {
                                if let Some(slot) = d.tf.get_mut(tok) { *slot += w; } else { d.tf.insert(tok.to_owned(), w); }
                                if is_t && !d.title_stems.contains(tok) { d.title_stems.insert(tok.to_owned()); }
                                if rec_p && !adj_set.is_empty() {
                                    if let Some(p) = prev {
                                        if adj_set.contains(&(p, tok)) {
                                            d.pairs.insert((p.to_owned(), tok.to_owned()));
                                        }
                                    }
                                }
                            }
                            prev = Some(tok);
                        }
                    }
                }
            }
        }
        Backend::Fts5 => {}
    }
    Ok(docs)
}

fn corpus_term_df(conn: &Connection, backend: Backend, terms: &[String], include_del: i64) -> Result<HashMap<String, usize>> {
    let mut df_map = HashMap::new();
    match backend {
        Backend::Fts5 if !terms.is_empty() => {
            let mut s = conn.prepare_cached("SELECT COUNT(*) FROM done_index_fts JOIN done_index d ON d.task_id = done_index_fts.rowid WHERE done_index_fts MATCH ?1 AND (?2 = 1 OR d.deleted = 0)")?;
            for w in terms { df_map.insert(w.clone(), s.query_row(params![fts_quote(w), include_del], |r| r.get(0)).unwrap_or(0)); }
        }
        Backend::InvertedBm25 => for ch in terms.chunks(SQL_CHUNK - 1) {
            let sql = format!("SELECT p.term, COUNT(DISTINCT p.task_id) FROM done_index_postings p JOIN done_index d ON d.task_id = p.task_id WHERE p.term IN ({}) AND (?{} = 1 OR d.deleted = 0) GROUP BY p.term",
                placeholders(1, ch.len()), ch.len() + 1);
            let mut s = conn.prepare(&sql)?;
            for row in s.query_map(params_from_iter(term_args(ch, include_del)), |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))? {
                let (t, df) = row?; df_map.insert(t, df);
            }
        },
        Backend::Fts5 => {}
    }
    Ok(df_map)
}

pub fn search(conn: &Connection, query: &str, opts: &SearchOptions, backend: Backend) -> Result<Vec<SearchHit>> {
    let total_docs: usize = conn.prepare_cached(if opts.include_deleted { "SELECT COUNT(*) FROM done_index" } else { "SELECT COUNT(*) FROM done_index WHERE deleted = 0" })?.query_row([], |r| r.get(0))?;
    if total_docs == 0 || opts.limit == 0 { return Ok(Vec::new()); }

    let asked = tokenize(query);
    let mut written = BTreeMap::new();
    for (st, raw) in &asked { written.entry(st.clone()).or_insert_with(|| raw.clone()); }
    let adj_pairs: BTreeSet<(String, String)> = asked.windows(2).filter(|w| w[0].0 != w[1].0).map(|w| (w[0].0.clone(), w[1].0.clone())).collect();
    let (query_refs, named_ids, query_files) = (refs_in(query), task_ids_in_query(query), normalized_files(&opts.files));
    if written.is_empty() && query_refs.is_empty() && named_ids.is_empty() && query_files.is_empty() { return Ok(Vec::new()); }

    let include_del = i64::from(opts.include_deleted);
    let (mut cand_ids, mut fts_scores) = (BTreeSet::<u32>::new(), HashMap::<u32, f64>::new());
    let terms: Vec<String> = written.keys().cloned().collect();

    match backend {
        Backend::Fts5 => {
            let fts_terms: Vec<String> = terms.iter().map(|t| fts_quote(t))
                .chain(query_refs.iter().map(|r| fts_quote(&r.to_ascii_lowercase()))).collect();
            if !fts_terms.is_empty() {
                let pool = opts.limit.saturating_mul(10).clamp(50, 500) as i64;
                let mut s = conn.prepare_cached(
                    "SELECT done_index_fts.rowid, bm25(done_index_fts, 3.0, 2.0, 1.0, 1.0, 1.0, 4.0) AS rank
                     FROM done_index_fts JOIN done_index d ON d.task_id = done_index_fts.rowid
                     WHERE done_index_fts MATCH ?1 AND (?3 = 1 OR d.deleted = 0) ORDER BY rank ASC LIMIT ?2",
                )?;
                for row in s.query_map(params![fts_terms.join(" OR "), pool, include_del], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, f64>(1)?)))? {
                    let (id, neg) = row?;
                    cand_ids.insert(id);
                    fts_scores.insert(id, (-neg).max(0.0));
                }
            }
        }
        Backend::InvertedBm25 => for ch in terms.chunks(SQL_CHUNK - 1) {
            let sql = format!("SELECT DISTINCT p.task_id FROM done_index_postings p JOIN done_index d ON d.task_id = p.task_id WHERE p.term IN ({}) AND (?{} = 1 OR d.deleted = 0)",
                placeholders(1, ch.len()), ch.len() + 1);
            let mut s = conn.prepare(&sql)?;
            for id in s.query_map(params_from_iter(term_args(ch, include_del)), |r| r.get::<_, u32>(0))? { cand_ids.insert(id?); }
        },
    }
    cand_ids.extend(&named_ids);

    let lookup_cap = opts.limit.saturating_mul(20).clamp(100, 1000) as i64;
    if !query_files.is_empty() {
        for ch in query_files.chunks(SQL_CHUNK - 2) {
            let sql = format!(
                "SELECT DISTINCT f.task_id FROM done_index_files f JOIN done_index d ON d.task_id = f.task_id \
                 WHERE f.file IN ({}) AND (?{} = 1 OR d.deleted = 0) ORDER BY d.done_at DESC, d.task_id DESC LIMIT ?{}",
                placeholders(1, ch.len()), ch.len() + 1, ch.len() + 2
            );
            let args: Vec<SqlVal> = ch.iter().map(|s| SqlVal::Text(s.clone()))
                .chain([SqlVal::Integer(include_del), SqlVal::Integer(lookup_cap)]).collect();
            let mut s = conn.prepare(&sql)?;
            for id in s.query_map(params_from_iter(args), |r| r.get::<_, u32>(0))? { cand_ids.insert(id?); }
        }
    }
    if !query_refs.is_empty() {
        for ch in query_refs.chunks(SQL_CHUNK - 2) {
            let sql = format!(
                "SELECT DISTINCT r.task_id FROM done_index_refs r JOIN done_index d ON d.task_id = r.task_id \
                 WHERE r.ref_id IN ({}) AND (?{} = 1 OR d.deleted = 0) ORDER BY d.done_at DESC, d.task_id DESC LIMIT ?{}",
                placeholders(1, ch.len()), ch.len() + 1, ch.len() + 2
            );
            let args: Vec<SqlVal> = ch.iter().map(|s| SqlVal::Text(s.clone()))
                .chain([SqlVal::Integer(include_del), SqlVal::Integer(lookup_cap)]).collect();
            let mut s = conn.prepare(&sql)?;
            for id in s.query_map(params_from_iter(args), |r| r.get::<_, u32>(0))? { cand_ids.insert(id?); }
        }
    }
    if let Some(ex) = opts.exclude { cand_ids.remove(&ex); }

    let candidates = fetch_rows_by_ids(conn, &cand_ids.into_iter().collect::<Vec<_>>(), opts.include_deleted)?;
    if candidates.is_empty() { return Ok(Vec::new()); }
    let docs = load_features(conn, backend, candidates, &written, &terms, &adj_pairs)?;

    let corpus_avg_sql = if opts.include_deleted { "SELECT AVG(doc_len) FROM done_index_stats" }
        else { "SELECT AVG(s.doc_len) FROM done_index_stats s JOIN done_index d ON d.task_id = s.task_id WHERE d.deleted = 0" };
    let avg_len: f64 = conn.prepare_cached(corpus_avg_sql)?.query_row([], |r| r.get::<_, Option<f64>>(0)).ok().flatten().filter(|v| *v > 0.0)
        .unwrap_or_else(|| {
            let avg = docs.iter().map(|d| d.doc_len).sum::<f64>() / (docs.len() as f64);
            if avg > 0.0 { avg } else { 1.0 }
        });

    let term_df = corpus_term_df(conn, backend, &terms, include_del)?;
    let pair_idf: HashMap<_, _> = adj_pairs.iter().map(|p| (p.clone(), idf(total_docs, docs.iter().filter(|d| d.pairs.contains(p)).count()))).collect();
    let ref_idf: HashMap<_, _> = query_refs.iter().map(|r| (r.clone(), idf(total_docs, docs.iter().filter(|d| d.refs.contains(r)).count()))).collect();
    let file_idf: HashMap<_, _> = query_files.iter().map(|f| (f.clone(), idf(total_docs, docs.iter().filter(|d| d.files.contains(f)).count()))).collect();

    struct ScoredCand {
        doc_idx: usize, score: f64, word_score: f64, said_idf: f64, by_id: bool,
        matched_words: Vec<String>, matched_ids: Vec<String>, matched_files: Vec<String>,
    }

    let mut raw_hits: Vec<ScoredCand> = Vec::new();
    for (doc_idx, d) in docs.iter().enumerate() {
        let (mut word_score, mut said_idf, mut matched_words) = (0.0, 0.0, Vec::new());
        for (st, orig) in &written {
            if let Some(&tf_val) = d.tf.get(st) {
                let t_idf = idf(total_docs, *term_df.get(st).unwrap_or(&1));
                word_score += t_idf * (tf_val * (BM25_K1 + 1.0)) / (tf_val + BM25_K1 * (1.0 - BM25_B + BM25_B * d.doc_len / avg_len));
                if d.title_stems.contains(st) { word_score += BONUS_TITLE_MATCH * t_idf; }
                matched_words.push(orig.clone());
                said_idf += t_idf;
            }
        }
        if let Some(&fts) = fts_scores.get(&d.row.task_id) { if word_score > 0.0 { word_score += fts.min(5.0) * 0.02; } }
        for (p, p_idf) in &pair_idf { if d.pairs.contains(p) { word_score += *p_idf; } }

        let (mut score, mut matched_ids, mut matched_files) = (word_score, Vec::new(), Vec::new());
        for (r, r_idf) in &ref_idf { if d.refs.contains(r) { score += WEIGHT_REF * *r_idf; matched_ids.push(r.clone()); } }
        let by_id = named_ids.contains(&d.row.task_id);
        if by_id { score += WEIGHT_REF * idf(total_docs, 1).max(1.0); matched_ids.push(format!("#{}", d.row.task_id)); }
        for (f, f_idf) in &file_idf { if d.files.contains(f) { score += WEIGHT_FILE_EXACT * *f_idf; matched_files.push(f.clone()); } }
        if score <= 0.0 { continue; }

        raw_hits.push(ScoredCand {
            doc_idx, score: (score * 100.0).round() / 100.0, word_score, said_idf, by_id,
            matched_words, matched_ids, matched_files,
        });
    }

    let best_word = raw_hits.iter().map(|h| h.word_score).fold(0.0_f64, f64::max);
    let need_words = written.len().min(2);
    let enough_idf = idf(total_docs, if total_docs <= 5 { total_docs } else { 1 }).min(2.0);
    let floor_score = opts.floor * idf(total_docs, 1);

    let mut kept: Vec<ScoredCand> = raw_hits.into_iter().filter(|h| {
        h.by_id || !h.matched_ids.is_empty() || !h.matched_files.is_empty()
            || ((h.said_idf >= enough_idf || (!written.is_empty() && h.matched_words.len() >= written.len()))
                && h.matched_words.len() >= need_words && h.word_score >= opts.near * best_word && h.word_score >= floor_score)
    }).collect();
    kept.sort_by(|a, b| b.by_id.cmp(&a.by_id)
        .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal))
        .then_with(|| docs[b.doc_idx].row.done_at.cmp(&docs[a.doc_idx].row.done_at))
        .then_with(|| docs[b.doc_idx].row.task_id.cmp(&docs[a.doc_idx].row.task_id)));
    Ok(kept.into_iter().take(opts.limit).map(|c| {
        let r = &docs[c.doc_idx].row;
        let snippet = build_snippet(r, &c.matched_words, &c.matched_ids);
        SearchHit {
            task_id: r.task_id, title: r.title.clone(), outcome: r.outcome.clone(), done_at: r.done_at,
            deleted: r.deleted, deleted_at: r.deleted_at, provider: r.provider.clone(),
            commit_sha: r.commit_sha.clone(), files: r.files.clone(), ids: r.ids.clone(),
            matched_words: c.matched_words, matched_ids: c.matched_ids, matched_files: c.matched_files,
            snippet, score: c.score, stamp: r.stamp.clone(),
        }
    }).collect())
}

pub fn format_hits_text(hits: &[SearchHit]) -> String {
    if hits.is_empty() { return "No matching done tasks found.".to_owned(); }
    let mut lines = Vec::new();
    for h in hits {
        lines.push(format!("#{:<4} {:<9} ({:.2}) {}{}", h.task_id, h.outcome, h.score, h.title, if h.deleted { " [archived tombstone]" } else { "" }));
        let reasons: Vec<String> = [("ids", &h.matched_ids), ("files", &h.matched_files), ("words", &h.matched_words)]
            .into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}: {}", v.join(", "))).collect();
        if !reasons.is_empty() { lines.push(format!("      matched {}", reasons.join(" · "))); }
        if !h.files.is_empty() {
            let shown: Vec<&str> = h.files.iter().take(5).map(String::as_str).collect();
            let extra = h.files.len().saturating_sub(shown.len());
            lines.push(format!("      files: {}{}", shown.join(", "), if extra > 0 { format!(" (+{extra} more)") } else { String::new() }));
        }
    }
    lines.join("\n")
}
