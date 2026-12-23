//! Taking over cards another run left behind (F95), and approving or denying a waiting request when
//! Robert says so (F188).
//!
//! A card is held by the card that opened it (its parent), unless a takeover or transfer moved it;
//! moves are kept in the `claim_owner` table and logged, append-only, in `claim_log`. A card with no
//! parent and no move is Robert's.
//!
//! - `claim` and `claim_tree` take only what is abandoned: never a card whose session is live, never
//!   a card whose holder is live, never a root (a root stays with Robert), never your own run.
//! - `transfer` hands a card you hold to another open card.
//! - `request_takeover` asks for a live card instead of taking it; `approve`/`deny` answer it.
//! - `approve`/`deny` run only with Robert's explicit word: a `UserWord` the caller had to build from
//!   a `--user` flag Robert told it to pass, or from Robert's own token. There is no default, no
//!   environment variable and no automatic path; without it the answer is a refusal.
//!
//! SOURCE: the rules and messages of `claim`, `claim-tree`, `request-takeover`, `transfer`,
//! `approve` and `deny` in src/orchestrator.ts (r-spring/entomatical, branch
//! development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
//! its LICENSE file). Changes: rewritten in Rust over SQLite; a card's state comes from the caller as
//! `Card`; the 10-minute claim hold, orchestrator flags and council ops are left out; approve/deny
//! additionally require `UserWord`.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CLAIM_FILE: &str = "claims.sqlite3";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS claim_owner (
        card INTEGER PRIMARY KEY,
        owner INTEGER,
        at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS claim_ask (
        card INTEGER PRIMARY KEY,
        kind TEXT NOT NULL CHECK(kind IN ('takeover','plan')),
        asker INTEGER,
        at INTEGER NOT NULL,
        reason TEXT NOT NULL DEFAULT ''
    ) STRICT;
    CREATE TABLE IF NOT EXISTS claim_log (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        card INTEGER NOT NULL,
        op TEXT NOT NULL,
        via TEXT NOT NULL,
        from_owner INTEGER,
        to_owner INTEGER,
        by INTEGER,
        reason TEXT NOT NULL DEFAULT ''
    ) STRICT;
    CREATE INDEX IF NOT EXISTS claim_log_by_card ON claim_log(card, id);
    CREATE TRIGGER IF NOT EXISTS claim_log_no_update BEFORE UPDATE ON claim_log
        BEGIN SELECT RAISE(ABORT, 'claim_log is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS claim_log_no_delete BEFORE DELETE ON claim_log
        BEGIN SELECT RAISE(ABORT, 'claim_log is append-only'); END;
";

/// What the takeover rules need to know about a card.
#[derive(Debug, Clone)]
pub struct Card {
    pub id: u32,
    pub title: String,
    pub parent: Option<u32>,
    /// Done or cancelled.
    pub done: bool,
    /// Its session is live: running, starting or held by a terminal.
    pub active: bool,
    /// In a governed run (F111), which keeps its own rules.
    pub governed: bool,
}

/// Robert's explicit word, the only key to `approve` and `deny`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserWord {
    /// `--user`, passed by Robert outside a card session.
    Flag,
    /// `--token <t>`, Robert's own operator token.
    Token(String),
}

/// One message the board should send after a move or an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub card: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub summary: String,
    pub moved: Vec<u32>,
    pub notices: Vec<Notice>,
    /// The card event the board records (`PlanApproved`, `TakeoverGranted`, ...), when there is one.
    pub event: Option<&'static str>,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn begin_immediate(conn: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?)
}

fn enable_wal(conn: &Connection) -> Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
    Ok(())
}

pub fn open(state_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let conn = Connection::open(state_dir.join(CLAIM_FILE))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    enable_wal(&conn)?;
    ensure(&conn)?;
    Ok(conn)
}

pub fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    Ok(())
}

fn find(cards: &[Card], id: u32) -> Result<&Card> {
    cards.iter().find(|c| c.id == id).with_context(|| format!("No card {id}"))
}

fn label(cards: &[Card], id: Option<u32>) -> String {
    match id {
        None => "Robert".to_string(),
        Some(id) => match cards.iter().find(|c| c.id == id) {
            Some(c) => format!("Card {id} ({})", c.title),
            None => format!("Card {id}"),
        },
    }
}

/// Who holds a card now: the last move, else the card that opened it. None is Robert.
pub fn owner_of(conn: &Connection, cards: &[Card], id: u32) -> Result<Option<u32>> {
    let moved: Option<Option<u32>> =
        conn.query_row("SELECT owner FROM claim_owner WHERE card = ?1", [id], |r| r.get(0)).optional()?;
    match moved {
        Some(owner) => Ok(owner),
        None => Ok(find(cards, id)?.parent),
    }
}

/// The holders above a card, nearest first. Stops on a cycle.
fn holders(conn: &Connection, cards: &[Card], id: u32) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    let mut cur = id;
    while let Some(up) = owner_of(conn, cards, cur)? {
        if up == id || out.contains(&up) || cards.iter().all(|c| c.id != up) {
            break;
        }
        out.push(up);
        cur = up;
    }
    Ok(out)
}

/// The top of a card's run.
fn root_of(conn: &Connection, cards: &[Card], id: u32) -> Result<u32> {
    Ok(holders(conn, cards, id)?.last().copied().unwrap_or(id))
}

fn same_run(conn: &Connection, cards: &[Card], a: u32, b: u32) -> Result<bool> {
    Ok(root_of(conn, cards, a)? == root_of(conn, cards, b)?)
}

/// Every card held, directly or not, by `id`.
fn below(conn: &Connection, cards: &[Card], id: u32) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    for c in cards {
        if c.id != id && holders(conn, cards, c.id)?.contains(&id) {
            out.push(c.id);
        }
    }
    Ok(out)
}

fn set_owner(conn: &Connection, card: u32, owner: Option<u32>) -> Result<()> {
    conn.execute(
        "INSERT INTO claim_owner (card, owner, at) VALUES (?1, ?2, ?3)
         ON CONFLICT(card) DO UPDATE SET owner = excluded.owner, at = excluded.at",
        params![card, owner, now()],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn log(conn: &Connection, card: u32, op: &str, via: &str, from: Option<u32>, to: Option<u32>, by: Option<u32>, reason: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO claim_log (at, card, op, via, from_owner, to_owner, by, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![now(), card, op, via, from, to, by, reason],
    )?;
    Ok(())
}

fn need_reason(op: &str, reason: &str) -> Result<()> {
    if reason.trim().is_empty() {
        bail!("{op}: give a --reason");
    }
    if reason.chars().count() > 500 {
        bail!("{op}: the reason is longer than 500 characters");
    }
    Ok(())
}

/// Why `by` may not take `target` alone, or None when it may.
fn claim_refusal(conn: &Connection, cards: &[Card], by: u32, target: &Card) -> Result<Option<String>> {
    let owner = owner_of(conn, cards, target.id)?;
    let ask = || format!("Ask with `entomatica request-takeover {} --reason \"...\"`", target.id);
    if target.id == by || owner == Some(by) {
        return Ok(Some(format!("claim: card {} is already yours", target.id)));
    }
    if holders(conn, cards, by)?.contains(&target.id) {
        return Ok(Some(format!("claim: card {} holds your own card; that would create a cycle", target.id)));
    }
    if target.done {
        return Ok(Some(format!("claim: card {} is Done; nothing to take over", target.id)));
    }
    if target.governed || find(cards, by)?.governed {
        return Ok(Some(format!("governed run {} keeps its own rules", target.id)));
    }
    let Some(holder) = owner else {
        return Ok(Some(format!("Card {} is a root; a root stays with Robert. {}", target.id, ask())));
    };
    if target.active {
        return Ok(Some(format!("Card {} is running; it is not abandoned. {}", target.id, ask())));
    }
    if cards.iter().any(|c| c.id == holder && c.active) {
        return Ok(Some(format!("Card {} is held by {}, which is still running. {}", target.id, label(cards, Some(holder)), ask())));
    }
    Ok(None)
}

/// Takes one abandoned card for `by`.
pub fn claim(conn: &Connection, cards: &[Card], by: u32, target: u32, reason: &str) -> Result<Outcome> {
    need_reason("claim", reason)?;
    let card = find(cards, target)?;
    find(cards, by)?;
    let tx = begin_immediate(conn)?;
    if let Some(why) = claim_refusal(&tx, cards, by, card)? {
        bail!(why);
    }
    let from = owner_of(&tx, cards, target)?;
    set_owner(&tx, target, Some(by))?;
    log(&tx, target, "takeover", "claim", from, Some(by), Some(by), reason)?;
    tx.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = 'takeover'", [target])?;
    tx.commit()?;
    let mut notices = vec![Notice { card: target, text: format!("taken over by {}: {}", label(cards, Some(by)), reason.trim()) }];
    if let Some(f) = from {
        notices.push(Notice { card: f, text: format!("Card {target} was taken over by {}: {}", label(cards, Some(by)), reason.trim()) });
    }
    Ok(Outcome { summary: format!("Took over card {target}."), moved: vec![target], notices, event: Some("TakenOver") })
}

/// Takes what a finished or idle run left behind: every open card under `root`, and `root` itself
/// unless it is Robert's. Refuses all of it when any card in the run is live.
pub fn claim_tree(conn: &Connection, cards: &[Card], by: u32, root: u32, reason: &str) -> Result<Outcome> {
    need_reason("claim-tree", reason)?;
    let top = find(cards, root)?;
    let me = find(cards, by)?;
    if top.governed || me.governed {
        bail!("governed run {root} keeps its own rules");
    }
    let tx = begin_immediate(conn)?;
    if root == by || same_run(&tx, cards, by, root)? {
        bail!("claim-tree: card {root} is in your own run");
    }
    let under = below(&tx, cards, root)?;
    let owner = owner_of(&tx, cards, root)?;
    let mut run = vec![root];
    run.extend(&under);
    if let Some(h) = owner {
        run.push(h);
    }
    if let Some(live) = run.iter().filter_map(|id| cards.iter().find(|c| c.id == *id)).find(|c| c.active) {
        bail!(
            "Card {} is running; claim-tree takes only a finished or idle run. Ask with `entomatica request-takeover {root} --reason \"...\"`",
            live.id
        );
    }
    let mut moved = Vec::new();
    if owner.is_some() && !top.done && owner != Some(by) {
        set_owner(&tx, root, Some(by))?;
        log(&tx, root, "takeover", "claim-tree", owner, Some(by), Some(by), reason)?;
        moved.push(root);
    }
    // When the root itself moves, everything under it follows through it. When the root is Robert's,
    // the open cards it holds move, and so do open cards whose holder is a done card of the run;
    // deeper cards follow through their own holder.
    for id in &under {
        if moved.contains(&root) {
            break;
        }
        let c = find(cards, *id)?;
        if c.done {
            continue;
        }
        let from = owner_of(&tx, cards, *id)?;
        let orphaned = from.is_some_and(|h| h == root || cards.iter().any(|x| x.id == h && x.done));
        if !orphaned || from == Some(by) {
            continue;
        }
        set_owner(&tx, *id, Some(by))?;
        log(&tx, *id, "takeover", "claim-tree", from, Some(by), Some(by), reason)?;
        moved.push(*id);
    }
    if moved.is_empty() {
        bail!("claim-tree: nothing to take under {root}");
    }
    for id in &moved {
        tx.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = 'takeover'", [id])?;
    }
    tx.commit()?;
    let notices = moved
        .iter()
        .map(|id| Notice { card: *id, text: format!("taken over by {}: {}", label(cards, Some(by)), reason.trim()) })
        .collect();
    let list = moved.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    Ok(Outcome { summary: format!("Took over {list}."), moved, notices, event: Some("TakenOver") })
}

/// Hands a card `by` holds to another open card.
pub fn transfer(conn: &Connection, cards: &[Card], by: u32, card: u32, to: u32, reason: &str) -> Result<Outcome> {
    let target = find(cards, card)?;
    let dest = find(cards, to)?;
    find(cards, by)?;
    if to == by {
        bail!("transfer: that card is you");
    }
    if dest.done {
        bail!("transfer: card {to} is done; give it to a card that still works");
    }
    if target.governed || dest.governed {
        bail!("governed run {card} keeps its own rules");
    }
    if reason.chars().count() > 500 {
        bail!("transfer: the reason is longer than 500 characters");
    }
    let tx = begin_immediate(conn)?;
    if owner_of(&tx, cards, card)? != Some(by) {
        bail!("transfer: you do not hold card {card}");
    }
    if to == card || holders(&tx, cards, to)?.contains(&card) {
        bail!("transfer: card {to} is under card {card}; that would create a cycle");
    }
    set_owner(&tx, card, Some(to))?;
    log(&tx, card, "transfer", "transfer", Some(by), Some(to), Some(by), reason)?;
    tx.commit()?;
    let text = format!("handed to {}{}", label(cards, Some(to)), if reason.trim().is_empty() { String::new() } else { format!(": {}", reason.trim()) });
    Ok(Outcome {
        summary: format!("Handed card {card} to card {to}."),
        moved: vec![card],
        notices: vec![
            Notice { card, text: text.clone() },
            Notice { card: to, text: format!("You now hold card {card} ({}), {text}", target.title) },
        ],
        event: Some("HandedOver"),
    })
}

/// Asks for a card instead of taking it. Robert, or a card he tells to, answers.
pub fn request_takeover(conn: &Connection, cards: &[Card], by: u32, target: u32, reason: &str) -> Result<Outcome> {
    need_reason("request-takeover", reason)?;
    let card = find(cards, target)?;
    find(cards, by)?;
    if card.done {
        bail!("request-takeover: card {target} is Done; nothing to take over");
    }
    let tx = begin_immediate(conn)?;
    if target == by || owner_of(&tx, cards, target)? == Some(by) {
        bail!("request-takeover: card {target} is already yours");
    }
    if holders(&tx, cards, by)?.contains(&target) {
        bail!("request-takeover: card {target} holds your own card; that would create a cycle");
    }
    let asked: Option<(String, Option<u32>)> =
        tx.query_row("SELECT kind, asker FROM claim_ask WHERE card = ?1", [target], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if let Some((kind, asker)) = asked {
        if kind == "takeover" && asker == Some(by) {
            bail!("request-takeover: you already asked; the answer comes as a message");
        }
        bail!("Card {target} already has a request waiting; wait for its answer");
    }
    tx.execute(
        "INSERT INTO claim_ask (card, kind, asker, at, reason) VALUES (?1, 'takeover', ?2, ?3, ?4)",
        params![target, by, now(), reason.trim()],
    )?;
    tx.commit()?;
    Ok(Outcome {
        summary: format!("Asked to take over card {target}."),
        moved: vec![],
        notices: vec![],
        event: Some("TakeoverAsked"),
    })
}

/// Records that a card shows a plan preview waiting for approval.
pub fn request_plan(conn: &Connection, card: u32) -> Result<()> {
    let tx = begin_immediate(conn)?;
    let existing: Option<String> =
        tx.query_row("SELECT kind FROM claim_ask WHERE card = ?1", [card], |r| r.get(0)).optional()?;
    match existing.as_deref() {
        Some("plan") => return Ok(()),
        Some(kind) => bail!("request-plan: card {card} already has a {kind} request waiting"),
        None => {
            tx.execute(
                "INSERT INTO claim_ask (card, kind, asker, at) VALUES (?1, 'plan', ?1, ?2)",
                params![card, now()],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The request waiting on a card: (kind, asker, reason).
pub fn waiting(conn: &Connection, card: u32) -> Result<Option<(String, Option<u32>, String)>> {
    Ok(conn
        .query_row("SELECT kind, asker, reason FROM claim_ask WHERE card = ?1", [card], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?)
}

fn constant_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Checks Robert's word. Nothing else unlocks `approve`/`deny`.
pub fn check_word(op: &str, caller: Option<u32>, word: Option<&UserWord>, expected_token: Option<&str>) -> Result<&'static str> {
    match word {
        None => bail!(
            "{op}: needs Robert's explicit word. Pass --user only when he told you to answer, or --token with his token; it is never assumed"
        ),
        Some(UserWord::Flag) if caller.is_some() => bail!(
            "{op}: a card session cannot use --user; pass --token with Robert's token"
        ),
        Some(UserWord::Flag) => Ok("user-flag"),
        Some(UserWord::Token(t)) => match expected_token {
            Some(want) if !want.is_empty() && !t.is_empty() && constant_eq(t, want) => Ok("user-token"),
            _ => bail!("{op}: that token is not Robert's"),
        },
    }
}

fn answer(
    conn: &Connection,
    cards: &[Card],
    caller: Option<u32>,
    target: u32,
    approve: bool,
    word: Option<&UserWord>,
    expected_token: Option<&str>,
) -> Result<Outcome> {
    let op = if approve { "approve" } else { "deny" };
    let via = check_word(op, caller, word, expected_token)?;
    let card = find(cards, target)?;
    if let Some(c) = caller {
        if find(cards, c)?.governed {
            bail!("governed run {c} keeps its own rules");
        }
    }
    if card.governed {
        bail!("governed run {target} keeps its own rules");
    }
    let tx = begin_immediate(conn)?;
    let Some((kind, asker, _reason)) = waiting(&tx, target)? else {
        bail!("{op}: nothing waits for an answer on card {target}");
    };
    if kind == "plan" && !approve {
        bail!("deny: plan previews can only be approved");
    }
    if let Some(c) = caller {
        let own = if kind == "plan" {
            same_run(&tx, cards, c, target)?
        } else {
            asker.is_some_and(|a| a == c) || match asker {
                Some(a) => same_run(&tx, cards, c, a)?,
                None => false,
            }
        };
        if own {
            bail!("{op}: that is your own run's request; Robert or a card outside the run answers it");
        }
    }
    let who = label(cards, caller);
    let deleted = tx.execute("DELETE FROM claim_ask WHERE card = ?1 AND kind = ?2", params![target, kind])?;
    if deleted != 1 {
        bail!("{op}: nothing waits for an answer on card {target}");
    }
    let out = if kind == "plan" {
        log(&tx, target, "plan-approved", via, None, None, caller, "")?;
        Outcome {
            summary: format!("Approved the plan on card {target}."),
            moved: vec![],
            notices: vec![Notice { card: target, text: format!("Plan approved by {who}") }],
            event: Some("PlanApproved"),
        }
    } else if approve {
        let from = owner_of(&tx, cards, target)?;
        set_owner(&tx, target, asker)?;
        log(&tx, target, "takeover", via, from, asker, caller, "")?;
        let mut notices = vec![Notice { card: target, text: format!("taken over by {}", label(cards, asker)) }];
        if let Some(a) = asker {
            notices.push(Notice { card: a, text: format!("Takeover granted by {who}") });
        }
        Outcome { summary: format!("Granted the takeover of card {target}."), moved: vec![target], notices, event: Some("TakeoverGranted") }
    } else {
        log(&tx, target, "takeover-denied", via, None, asker, caller, "")?;
        let notices = asker.map(|a| vec![Notice { card: a, text: format!("{who} denied your request") }]).unwrap_or_default();
        Outcome { summary: format!("Denied the takeover of card {target}."), moved: vec![], notices, event: Some("TakeoverDenied") }
    };
    tx.commit()?;
    Ok(out)
}

/// Approves a waiting plan preview or takeover request, only with Robert's word.
pub fn approve(conn: &Connection, cards: &[Card], caller: Option<u32>, target: u32, word: Option<&UserWord>, expected_token: Option<&str>) -> Result<Outcome> {
    answer(conn, cards, caller, target, true, word, expected_token)
}

/// Denies a waiting takeover request, only with Robert's word.
pub fn deny(conn: &Connection, cards: &[Card], caller: Option<u32>, target: u32, word: Option<&UserWord>, expected_token: Option<&str>) -> Result<Outcome> {
    answer(conn, cards, caller, target, false, word, expected_token)
}

/// `entomatica claim|claim-tree|transfer|request-takeover|approve|deny ...`.
///
/// claim <id> --reason R | claim-tree <id> --reason R | request-takeover <id> --reason R
/// transfer <id> --to N [--reason R]
/// approve|deny <id> (--user | --token T)
pub fn cli(conn: &Connection, cards: &[Card], caller: Option<u32>, expected_token: Option<&str>, args: &[String]) -> Result<Outcome> {
    let Some((verb, rest)) = args.split_first() else { bail!("usage: claim|claim-tree|transfer|request-takeover|approve|deny <id> ...") };
    let (mut id, mut reason, mut to, mut word) = (None::<u32>, String::new(), None::<u32>, None::<UserWord>);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--reason" => reason = it.next().context("--reason needs text")?.clone(),
            "--to" => to = Some(it.next().context("--to needs a card id")?.parse().context("--to needs a card id")?),
            "--user" => {
                if matches!(word, Some(UserWord::Token(_))) {
                    bail!("{verb}: pass either --user or --token, not both");
                }
                word = Some(UserWord::Flag);
            }
            "--token" => {
                let value = it.next().context("--token needs a value")?.clone();
                if matches!(word, Some(UserWord::Flag)) {
                    bail!("{verb}: pass either --user or --token, not both");
                }
                word = Some(UserWord::Token(value));
            }
            other if id.is_none() => id = Some(other.parse().with_context(|| format!("not a card id: {other}"))?),
            other => bail!("{verb}: unexpected {other}"),
        }
    }
    let id = id.with_context(|| format!("{verb}: name a card"))?;
    let me = || caller.with_context(|| format!("{verb}: run this from a card's session"));
    match verb.as_str() {
        "claim" => claim(conn, cards, me()?, id, &reason),
        "claim-tree" => claim_tree(conn, cards, me()?, id, &reason),
        "request-takeover" => request_takeover(conn, cards, me()?, id, &reason),
        "transfer" | "handoff" => transfer(conn, cards, me()?, id, to.context("transfer: give --to <card>")?, &reason),
        "approve" => approve(conn, cards, caller, id, word.as_ref(), expected_token),
        "deny" => deny(conn, cards, caller, id, word.as_ref(), expected_token),
        other => bail!("unknown command {other}"),
    }
}
