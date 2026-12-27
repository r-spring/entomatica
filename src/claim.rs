//! Taking over abandoned cards (F95) and user-only approvals/denials (F188).
//! SOURCE: `claim`, `claim-tree`, `request-takeover`, `transfer`, `approve`, `deny` in
//! `src/orchestrator.ts` (r-spring/entomatical `development/entomatica` @ `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`,
//! GNU GPL version 3). Rewritten in Rust over SQLite with `UserWord` enforcement.

use crate::util::{cli::CliArgs, fsx::read_capped, path::is_symlink_or_reparse, sql::open_wal_db, time::now_i64};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{collections::HashMap, io::Read, path::Path};

const MAX_TOKEN_BYTES: usize = 4096;

pub const CLAIM_FILE: &str = "claims.sqlite3";
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS claim_owner (card INTEGER PRIMARY KEY, owner INTEGER, at INTEGER NOT NULL) STRICT;
    CREATE TABLE IF NOT EXISTS claim_ask (card INTEGER PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('takeover','plan')), asker INTEGER, at INTEGER NOT NULL, reason TEXT NOT NULL DEFAULT '') STRICT;
    CREATE TABLE IF NOT EXISTS claim_log (id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, card INTEGER NOT NULL, op TEXT NOT NULL, via TEXT NOT NULL, from_owner INTEGER, to_owner INTEGER, by INTEGER, reason TEXT NOT NULL DEFAULT '') STRICT;
    CREATE INDEX IF NOT EXISTS claim_log_by_card ON claim_log(card, id);
    CREATE TRIGGER IF NOT EXISTS claim_log_no_update BEFORE UPDATE ON claim_log BEGIN SELECT RAISE(ABORT, 'claim_log is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS claim_log_no_delete BEFORE DELETE ON claim_log BEGIN SELECT RAISE(ABORT, 'claim_log is append-only'); END;
";

#[derive(Debug, Clone)]
pub struct Card { pub id: u32, pub title: String, pub parent: Option<u32>, pub done: bool, pub active: bool }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserWord { Flag, Token(String) }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice { pub card: u32, pub text: String }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome { pub summary: String, pub moved: Vec<u32>, pub notices: Vec<Notice>, pub event: Option<&'static str> }

/// Safe RAII transaction guard (`BEGIN IMMEDIATE` at top level, `SAVEPOINT` if nested).
struct Tx<'a> { conn: &'a Connection, nested: bool, done: bool }
impl<'a> Tx<'a> {
    fn begin(conn: &'a Connection) -> Result<Self> {
        let nested = !conn.is_autocommit();
        conn.execute_batch(if nested { "SAVEPOINT claim_tx" } else { "BEGIN IMMEDIATE" })?;
        Ok(Self { conn, nested, done: false })
    }
    fn commit(mut self) -> Result<()> {
        self.conn.execute_batch(if self.nested { "RELEASE SAVEPOINT claim_tx" } else { "COMMIT" })?;
        self.done = true;
        Ok(())
    }
}
impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.conn.execute_batch(if self.nested { "ROLLBACK TO SAVEPOINT claim_tx; RELEASE SAVEPOINT claim_tx" } else { "ROLLBACK" });
        }
    }
}

struct Graph<'a> { owners: HashMap<u32, Option<u32>>, by_id: HashMap<u32, &'a Card> }
impl<'a> Graph<'a> {
    fn load(conn: &Connection, cards: &'a [Card]) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT card, owner FROM claim_owner")?;
        let owners = stmt.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, Option<u32>>(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(Self { owners, by_id: cards.iter().map(|c| (c.id, c)).collect() })
    }
    fn owner(&self, id: u32) -> Option<u32> {
        self.owners.get(&id).copied().unwrap_or_else(|| self.by_id.get(&id).and_then(|c| c.parent))
    }
    fn holders(&self, id: u32) -> Vec<u32> {
        let (mut out, mut cur) = (Vec::new(), id);
        while let Some(up) = self.owner(cur) {
            if up == id || out.contains(&up) || !self.by_id.contains_key(&up) { break; }
            out.push(up);
            cur = up;
        }
        out
    }
    fn root(&self, id: u32) -> u32 { self.holders(id).last().copied().unwrap_or(id) }
    fn below(&self, cards: &[Card], id: u32) -> Vec<u32> {
        cards.iter().filter(|c| c.id != id && self.holders(c.id).contains(&id)).map(|c| c.id).collect()
    }
}

pub fn open(state_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let conn = open_wal_db(&state_dir.join(CLAIM_FILE), 5_000)?;
    ensure(&conn)?;
    Ok(conn)
}
pub fn ensure(conn: &Connection) -> Result<()> { conn.execute_batch(SCHEMA)?; Ok(()) }
fn find(cards: &[Card], id: u32) -> Result<&Card> { cards.iter().find(|c| c.id == id).with_context(|| format!("No card {id}")) }
fn label(cards: &[Card], id: Option<u32>) -> String {
    id.map_or_else(|| "the user".into(), |i| cards.iter().find(|c| c.id == i).map_or_else(|| format!("Card {i}"), |c| format!("Card {i} ({})", c.title)))
}
pub fn owner_of(conn: &Connection, cards: &[Card], id: u32) -> Result<Option<u32>> {
    match conn.query_row("SELECT owner FROM claim_owner WHERE card = ?1", [id], |r| r.get(0)).optional()? {
        Some(owner) => Ok(owner),
        None => Ok(find(cards, id)?.parent),
    }
}
fn log(conn: &Connection, card: u32, op: &str, via: &str, from: Option<u32>, to: Option<u32>, by: Option<u32>, reason: &str) -> Result<()> {
    conn.execute("INSERT INTO claim_log (at, card, op, via, from_owner, to_owner, by, reason) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)", params![now_i64(), card, op, via, from, to, by, reason])?;
    Ok(())
}
fn move_owner(conn: &Connection, card: u32, op: &str, via: &str, from: Option<u32>, to: Option<u32>, by: Option<u32>, reason: &str) -> Result<()> {
    conn.execute("INSERT INTO claim_owner (card, owner, at) VALUES (?1,?2,?3) ON CONFLICT(card) DO UPDATE SET owner=excluded.owner, at=excluded.at", params![card, to, now_i64()])?;
    log(conn, card, op, via, from, to, by, reason)
}
fn need_reason(op: &str, reason: &str) -> Result<()> {
    ensure!(!reason.trim().is_empty(), "{op}: give a --reason");
    ensure!(reason.chars().count() <= 500, "{op}: the reason is longer than 500 characters");
    Ok(())
}

pub fn claim(conn: &Connection, cards: &[Card], by: u32, target: u32, reason: &str) -> Result<Outcome> {
    need_reason("claim", reason)?;
    let (card, _) = (find(cards, target)?, find(cards, by)?);
    let tx = Tx::begin(conn)?;
    let g = Graph::load(tx.conn, cards)?;
    let from = g.owner(target);
    let ask = format!("Ask with `entomatica request-takeover {target} --reason \"...\"`");
    ensure!(target != by && from != Some(by), "claim: card {target} is already yours");
    ensure!(!g.holders(by).contains(&target), "claim: card {target} holds your own card; that would create a cycle");
    ensure!(!card.done, "claim: card {target} is Done; nothing to take over");
    let Some(holder) = from else { bail!("Card {target} is a root; a root stays with the user. {ask}"); };
    ensure!(!card.active, "Card {target} is running; it is not abandoned. {ask}");
    ensure!(!g.by_id.get(&holder).is_some_and(|c| c.active), "Card {target} is held by {}, which is still running. {ask}", label(cards, Some(holder)));
    move_owner(tx.conn, target, "takeover", "claim", from, Some(by), Some(by), reason)?;
    tx.conn.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = 'takeover'", [target])?;
    tx.commit()?;
    let by_lbl = label(cards, Some(by));
    let notices = vec![
        Notice { card: target, text: format!("taken over by {by_lbl}: {}", reason.trim()) },
        Notice { card: holder, text: format!("Card {target} was taken over by {by_lbl}: {}", reason.trim()) },
    ];
    Ok(Outcome { summary: format!("Took over card {target}."), moved: vec![target], notices, event: Some("TakenOver") })
}

pub fn claim_tree(conn: &Connection, cards: &[Card], by: u32, root: u32, reason: &str) -> Result<Outcome> {
    need_reason("claim-tree", reason)?;
    let (top, _) = (find(cards, root)?, find(cards, by)?);
    let tx = Tx::begin(conn)?;
    let g = Graph::load(tx.conn, cards)?;
    ensure!(root != by && g.root(by) != g.root(root), "claim-tree: card {root} is in your own run");
    let (under, owner) = (g.below(cards, root), g.owner(root));
    if let Some(live) = std::iter::once(root).chain(under.iter().copied()).chain(owner).filter_map(|id| g.by_id.get(&id).copied()).find(|c| c.active) {
        bail!("Card {} is running; claim-tree takes only a finished or idle run. Ask with `entomatica request-takeover {root} --reason \"...\"`", live.id);
    }
    let mut moved = Vec::new();
    if owner.is_some() && !top.done && owner != Some(by) {
        move_owner(tx.conn, root, "takeover", "claim-tree", owner, Some(by), Some(by), reason)?;
        moved.push(root);
    } else {
        for id in &under {
            let from = g.owner(*id);
            if g.by_id[id].done || from == Some(by) || !from.is_some_and(|h| h == root || g.by_id.get(&h).is_some_and(|x| x.done)) { continue; }
            move_owner(tx.conn, *id, "takeover", "claim-tree", from, Some(by), Some(by), reason)?;
            moved.push(*id);
        }
    }
    ensure!(!moved.is_empty(), "claim-tree: nothing to take under {root}");
    for id in &moved { tx.conn.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = 'takeover'", [id])?; }
    tx.commit()?;
    let by_lbl = label(cards, Some(by));
    let notices = moved.iter().map(|&id| Notice { card: id, text: format!("taken over by {by_lbl}: {}", reason.trim()) }).collect();
    let list = moved.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    Ok(Outcome { summary: format!("Took over {list}."), moved, notices, event: Some("TakenOver") })
}

pub fn transfer(conn: &Connection, cards: &[Card], by: u32, card: u32, to: u32, reason: &str) -> Result<Outcome> {
    let (target, dest, _) = (find(cards, card)?, find(cards, to)?, find(cards, by)?);
    ensure!(to != by, "transfer: that card is you");
    ensure!(!dest.done, "transfer: card {to} is done; give it to a card that still works");
    ensure!(reason.chars().count() <= 500, "transfer: the reason is longer than 500 characters");
    let tx = Tx::begin(conn)?;
    let g = Graph::load(tx.conn, cards)?;
    ensure!(g.owner(card) == Some(by), "transfer: you do not hold card {card}");
    ensure!(to != card && !g.holders(to).contains(&card), "transfer: card {to} is under card {card}; that would create a cycle");
    move_owner(tx.conn, card, "transfer", "transfer", Some(by), Some(to), Some(by), reason)?;
    tx.commit()?;
    let suf = if reason.trim().is_empty() { String::new() } else { format!(": {}", reason.trim()) };
    let text = format!("handed to {}{suf}", label(cards, Some(to)));
    Ok(Outcome {
        summary: format!("Handed card {card} to card {to}."), moved: vec![card], event: Some("HandedOver"),
        notices: vec![Notice { card, text: text.clone() }, Notice { card: to, text: format!("You now hold card {card} ({}), {text}", target.title) }],
    })
}

pub fn request_takeover(conn: &Connection, cards: &[Card], by: u32, target: u32, reason: &str) -> Result<Outcome> {
    need_reason("request-takeover", reason)?;
    let (card, _) = (find(cards, target)?, find(cards, by)?);
    ensure!(!card.done, "request-takeover: card {target} is Done; nothing to take over");
    let tx = Tx::begin(conn)?;
    let g = Graph::load(tx.conn, cards)?;
    ensure!(target != by && g.owner(target) != Some(by), "request-takeover: card {target} is already yours");
    ensure!(!g.holders(by).contains(&target), "request-takeover: card {target} holds your own card; that would create a cycle");
    if let Some((kind, asker, _)) = waiting(tx.conn, target)? {
        ensure!(!(kind == "takeover" && asker == Some(by)), "request-takeover: you already asked; the answer comes as a message");
        bail!("Card {target} already has a request waiting; wait for its answer");
    }
    tx.conn.execute("INSERT INTO claim_ask (card, kind, asker, at, reason) VALUES (?1,'takeover',?2,?3,?4)", params![target, by, now_i64(), reason.trim()])?;
    tx.commit()?;
    Ok(Outcome { summary: format!("Asked to take over card {target}."), moved: vec![], notices: vec![], event: Some("TakeoverAsked") })
}

pub fn request_plan(conn: &Connection, card: u32) -> Result<()> {
    let tx = Tx::begin(conn)?;
    match waiting(tx.conn, card)?.map(|(k, _, _)| k).as_deref() {
        Some("plan") => return Ok(()),
        Some(kind) => bail!("request-plan: card {card} already has a {kind} request waiting"),
        None => tx.conn.execute("INSERT INTO claim_ask (card, kind, asker, at) VALUES (?1,'plan',?1,?2)", params![card, now_i64()])?,
    };
    tx.commit()
}
pub fn waiting(conn: &Connection, card: u32) -> Result<Option<(String, Option<u32>, String)>> {
    Ok(conn.query_row("SELECT kind, asker, reason FROM claim_ask WHERE card = ?1", [card], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?)
}
pub fn check_word(op: &str, caller: Option<u32>, word: Option<&UserWord>, expected: Option<&str>) -> Result<&'static str> {
    let eq = |a: &str, b: &str| a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
    match word {
        None => bail!("{op}: needs the user's explicit word. Pass --user only when they told you to answer, or pass the user's token via --token-stdin, --token-file, ENTOMATICA_OPERATOR_TOKEN (or deprecated --token); it is never assumed"),
        Some(UserWord::Flag) if caller.is_some() => bail!("{op}: a card session cannot use --user; pass the user's token via --token-stdin, --token-file, or --token"),
        Some(UserWord::Flag) => Ok("user-flag"),
        Some(UserWord::Token(t)) if expected.is_some_and(|w| !w.is_empty() && !t.is_empty() && eq(t, w)) => Ok("user-token"),
        Some(UserWord::Token(_)) => bail!("{op}: that token is not the user's"),
    }
}

fn answer(conn: &Connection, cards: &[Card], caller: Option<u32>, target: u32, ok: bool, word: Option<&UserWord>, expected: Option<&str>) -> Result<Outcome> {
    let op = if ok { "approve" } else { "deny" };
    let via = check_word(op, caller, word, expected)?;
    let target_card = find(cards, target)?;
    if let Some(c) = caller { find(cards, c)?; }
    let tx = Tx::begin(conn)?;
    let Some((kind, asker, _)) = waiting(tx.conn, target)? else { bail!("{op}: nothing waits for an answer on card {target}"); };
    ensure!(kind != "plan" || ok, "deny: plan previews can only be approved");
    let g = Graph::load(tx.conn, cards)?;
    if let Some(c) = caller {
        let own = if kind == "plan" { g.root(c) == g.root(target) } else { asker.is_some_and(|a| a == c || g.root(c) == g.root(a)) };
        ensure!(!own, "{op}: that is your own run's request; the user or a card outside the run answers it");
    }
    if kind == "takeover" && ok {
        let Some(a) = asker else { bail!("approve: takeover request on card {target} has no requesting card"); };
        let asker_card = find(cards, a)?;
        ensure!(!target_card.done, "approve: card {target} is Done; cannot grant stale takeover");
        ensure!(!asker_card.done, "approve: requesting card {a} is Done; cannot grant stale takeover");
        ensure!(a != target, "approve: card {target} cannot take over itself");
        ensure!(!g.holders(a).contains(&target), "approve: card {target} holds requesting card {a}; granting takeover would create a cycle");
    }
    let who = label(cards, caller);
    ensure!(tx.conn.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = ?2", params![target, kind])? == 1, "{op}: nothing waits for an answer on card {target}");
    let out = if kind == "plan" {
        log(tx.conn, target, "plan-approved", via, None, None, caller, "")?;
        Outcome { summary: format!("Approved the plan on card {target}."), moved: vec![], notices: vec![Notice { card: target, text: format!("Plan approved by {who}") }], event: Some("PlanApproved") }
    } else if ok {
        move_owner(tx.conn, target, "takeover", via, g.owner(target), asker, caller, "")?;
        let mut notices = vec![Notice { card: target, text: format!("taken over by {}", label(cards, asker)) }];
        if let Some(a) = asker { notices.push(Notice { card: a, text: format!("Takeover granted by {who}") }); }
        Outcome { summary: format!("Granted the takeover of card {target}."), moved: vec![target], notices, event: Some("TakeoverGranted") }
    } else {
        log(tx.conn, target, "takeover-denied", via, None, asker, caller, "")?;
        let notices = asker.map(|a| vec![Notice { card: a, text: format!("{who} denied your request") }]).unwrap_or_default();
        Outcome { summary: format!("Denied the takeover of card {target}."), moved: vec![], notices, event: Some("TakeoverDenied") }
    };
    tx.commit()?;
    Ok(out)
}

pub fn approve(conn: &Connection, cards: &[Card], caller: Option<u32>, target: u32, word: Option<&UserWord>, expected_token: Option<&str>) -> Result<Outcome> {
    answer(conn, cards, caller, target, true, word, expected_token)
}
pub fn deny(conn: &Connection, cards: &[Card], caller: Option<u32>, target: u32, word: Option<&UserWord>, expected_token: Option<&str>) -> Result<Outcome> {
    answer(conn, cards, caller, target, false, word, expected_token)
}

fn read_token_file(path: &str) -> Result<String> {
    let p = Path::new(path);
    let meta = std::fs::symlink_metadata(p).with_context(|| format!("reading --token-file {path}"))?;
    ensure!(!is_symlink_or_reparse(p) && meta.is_file(), "--token-file {path} must be a regular file (not a symlink)");
    ensure!(meta.len() <= MAX_TOKEN_BYTES as u64, "--token-file {path} exceeds {MAX_TOKEN_BYTES} bytes");
    let buf = read_capped(p, MAX_TOKEN_BYTES + 1).with_context(|| format!("reading --token-file {path}"))?;
    ensure!(buf.len() <= MAX_TOKEN_BYTES, "--token-file {path} exceeds {MAX_TOKEN_BYTES} bytes");
    Ok(String::from_utf8(buf).context("--token-file is not valid UTF-8")?.trim().to_owned())
}

fn read_token_stdin() -> Result<String> {
    let mut buf = Vec::new();
    std::io::stdin().take((MAX_TOKEN_BYTES + 1) as u64).read_to_end(&mut buf).context("reading operator token from stdin")?;
    ensure!(buf.len() <= MAX_TOKEN_BYTES, "operator token from stdin exceeds {MAX_TOKEN_BYTES} bytes");
    Ok(String::from_utf8(buf).context("operator token from stdin is not valid UTF-8")?.trim().to_owned())
}

pub fn cli(conn: &Connection, cards: &[Card], caller: Option<u32>, expected_token: Option<&str>, args: &[String]) -> Result<Outcome> {
    let Some((verb, rest)) = args.split_first() else { bail!("usage: claim|claim-tree|transfer|request-takeover|approve|deny <id> ...") };
    let p = CliArgs::parse(rest, &["--reason", "--to", "--token", "--token-file"])?;
    p.reject_unknown(&["--reason", "--to", "--user", "--token", "--token-stdin", "--token-file"])?;
    let token_opts = usize::from(p.has("--token")) + usize::from(p.has("--token-stdin")) + usize::from(p.has("--token-file"));
    ensure!(token_opts <= 1, "{verb}: pass at most one of --token-stdin, --token-file, or --token");
    ensure!(!(p.has("--user") && token_opts > 0), "{verb}: pass either --user or a token option, not both");
    if let Some(extra) = p.positional.get(1) { bail!("{verb}: unexpected {extra}"); }
    let raw = p.positional.first().with_context(|| format!("{verb}: name a card"))?;
    let id: u32 = raw.parse().with_context(|| format!("not a card id: {raw}"))?;
    let reason = p.opt("--reason").unwrap_or("");
    let word = if p.has("--user") {
        Some(UserWord::Flag)
    } else if p.has("--token-stdin") {
        Some(UserWord::Token(read_token_stdin()?))
    } else if let Some(path) = p.opt("--token-file") {
        Some(UserWord::Token(read_token_file(path)?))
    } else if let Some(tok) = p.opt("--token") {
        Some(UserWord::Token(tok.to_owned()))
    } else if matches!(verb.as_str(), "approve" | "deny") {
        std::env::var("ENTOMATICA_OPERATOR_TOKEN").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).map(UserWord::Token)
    } else {
        None
    };
    let me = || caller.with_context(|| format!("{verb}: run this from a card's session"));
    match verb.as_str() {
        "claim" => claim(conn, cards, me()?, id, reason),
        "claim-tree" => claim_tree(conn, cards, me()?, id, reason),
        "request-takeover" => request_takeover(conn, cards, me()?, id, reason),
        "transfer" | "handoff" => transfer(conn, cards, me()?, id, p.opt_u32("--to")?.context("transfer: give --to <card>")?, reason),
        "approve" => approve(conn, cards, caller, id, word.as_ref(), expected_token),
        "deny" => deny(conn, cards, caller, id, word.as_ref(), expected_token),
        other => bail!("unknown command {other}"),
    }
}
