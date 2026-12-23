//! Milestone council (F113): saved members, a fixed read-only review package, independent
//! judgments pinned to that package, and one deterministic reconciliation rule.
//!
//! - Members are saved per run by Robert only (`caller == None`): id, role, provider, model, effort,
//!   weight and whether the member is required.
//! - `build_package` fixes what members review: the candidate `commit_sha`, a diff summary and an
//!   evidence digest. Its digest (via the caller's `hash_fn`) is the package's identity. Package and
//!   judgment rows are immutable (triggers refuse UPDATE and DELETE); the latest package is current.
//! - `judge` records one verdict per member per package and refuses a judgment whose digest is not
//!   the current package (a stale review never counts).
//! - `reconcile` is the only verdict: pending while a required member has not judged; `fail` when
//!   any member fails; `pass` when every required member passed and nobody raised concerns;
//!   `concerns` when only optional members raised them (non-blocking); `fail` otherwise (a required
//!   member's concerns block). Robert alone may override a `fail`/`concerns` for one exact package.
//! - `member_task_specs` returns visible, read-only (`plan` permission) task specs. Nothing here
//!   starts a provider session; the caller opens visible cards.
//!
//! SOURCE: the council model, review package, judgment and round evaluation of
//! src/council.ts (r-spring/entomatical, branch development/entomatica,
//! revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file).
//! Changes: rewritten in Rust over SQLite (`runs.sqlite3`); councils are saved per run instead of
//! in a revisioned `councils.json`; rubrics, findings, dispositions, quorum and round limits are
//! left out; verdicts are `pass`/`concerns`/`fail` with a rationale; reconciliation is the fixed
//! rule above plus an explicit user override; hashing is the caller's `hash_fn`.

use crate::runs::{immediate_tx, journal, now_secs, run as load_run};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub use crate::runs::HashFn;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS council_member (
        run INTEGER NOT NULL,
        id TEXT NOT NULL,
        role TEXT NOT NULL,
        provider TEXT NOT NULL,
        model TEXT NOT NULL,
        effort TEXT NOT NULL,
        weight INTEGER NOT NULL CHECK(weight >= 0),
        required INTEGER NOT NULL CHECK(required IN (0,1)),
        PRIMARY KEY(run, id)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS council_package (
        digest TEXT PRIMARY KEY,
        run INTEGER NOT NULL,
        commit_sha TEXT NOT NULL,
        diff_summary TEXT NOT NULL,
        evidence_digest TEXT NOT NULL,
        at INTEGER NOT NULL
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS council_package_fixed BEFORE UPDATE ON council_package
        BEGIN SELECT RAISE(ABORT, 'a review package is fixed'); END;
    CREATE TRIGGER IF NOT EXISTS council_package_kept BEFORE DELETE ON council_package
        BEGIN SELECT RAISE(ABORT, 'a review package is kept'); END;
    CREATE TABLE IF NOT EXISTS council_current (
        run INTEGER PRIMARY KEY,
        digest TEXT NOT NULL REFERENCES council_package(digest)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS council_judgment (
        run INTEGER NOT NULL,
        member TEXT NOT NULL,
        package_digest TEXT NOT NULL REFERENCES council_package(digest),
        verdict TEXT NOT NULL CHECK(verdict IN ('pass','concerns','fail')),
        rationale TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY(run, member, package_digest)
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS council_judgment_fixed BEFORE UPDATE ON council_judgment
        BEGIN SELECT RAISE(ABORT, 'a judgment is fixed'); END;
    CREATE TRIGGER IF NOT EXISTS council_judgment_kept BEFORE DELETE ON council_judgment
        BEGIN SELECT RAISE(ABORT, 'a judgment is kept'); END;
    CREATE TABLE IF NOT EXISTS council_override (
        run INTEGER NOT NULL,
        package_digest TEXT NOT NULL REFERENCES council_package(digest),
        reason TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY(run, package_digest)
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS council_override_fixed BEFORE UPDATE ON council_override
        BEGIN SELECT RAISE(ABORT, 'an override is fixed'); END;
    CREATE TRIGGER IF NOT EXISTS council_override_kept BEFORE DELETE ON council_override
        BEGIN SELECT RAISE(ABORT, 'an override is kept'); END;
    CREATE INDEX IF NOT EXISTS council_judgment_pkg ON council_judgment(run, package_digest);
";

/// Adds the council tables to any connection. Safe to call more than once.
pub fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Concerns,
    Fail,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Concerns => "concerns",
            Verdict::Fail => "fail",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "pass" => Verdict::Pass,
            "concerns" => Verdict::Concerns,
            "fail" => Verdict::Fail,
            _ => bail!("A verdict is pass, concerns or fail, not {s:?}"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub role: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    #[serde(default = "one")]
    pub weight: u32,
    #[serde(default)]
    pub required: bool,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Package {
    pub digest: String,
    pub run: i64,
    pub commit_sha: String,
    pub diff_summary: String,
    pub evidence_digest: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Judgment {
    pub member: String,
    pub package_digest: String,
    pub verdict: Verdict,
    pub rationale: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// `None` while there is no package or a required member has not judged it.
    pub verdict: Option<Verdict>,
    pub package_digest: Option<String>,
    pub commit_sha: Option<String>,
    pub overridden: bool,
    pub pending: Vec<String>,
    pub reasons: Vec<String>,
    pub pass_weight: u32,
    pub total_weight: u32,
    pub judgments: Vec<Judgment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MemberTask {
    pub member: String,
    pub role: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    /// Always `plan`: members review read-only.
    pub permission: &'static str,
    /// Always true: the caller opens a visible card, never a hidden session.
    pub visible: bool,
    pub package_digest: String,
    pub commit_sha: String,
    pub prompt: String,
}

fn valid_token(what: &str, s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 80 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b)) {
        bail!("Council member {what} {s:?} must be 1-80 letters, digits or - _ . : /");
    }
    Ok(())
}

/// Accepts a full git object name: 40 (SHA-1) or 64 (SHA-256) hexadecimal digits.
pub fn valid_commit(sha: &str) -> Result<()> {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{sha:?} is not a full commit hash (40 or 64 hex digits)");
    }
    Ok(())
}

/// Replaces a run's saved council. Robert only.
pub fn save_members(conn: &Connection, run: i64, caller: Option<i64>, members: &[Member]) -> Result<()> {
    if let Some(card) = caller {
        bail!("Only Robert saves a council; card {card} cannot");
    }
    if members.is_empty() {
        bail!("A council needs at least one member");
    }
    if !members.iter().any(|m| m.required) {
        bail!("A council needs at least one required member");
    }
    for (i, m) in members.iter().enumerate() {
        valid_token("id", &m.id)?;
        valid_token("role", &m.role)?;
        valid_token("provider", &m.provider)?;
        valid_token("model", &m.model)?;
        valid_token("effort", &m.effort)?;
        if members[..i].iter().any(|o| o.id == m.id) {
            bail!("Council member {} is listed twice", m.id);
        }
    }
    let tx = immediate_tx(conn)?;
    load_run(&tx, run)?;
    if let Some(pkg) = current_package(&tx, run)? {
        let has_judgments: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM council_judgment WHERE run = ?1 AND package_digest = ?2)",
            params![run, pkg.digest],
            |r| r.get(0),
        )?;
        if has_judgments {
            bail!("Cannot change council members while current package {} has judgments", short(&pkg.digest));
        }
    }
    tx.execute("DELETE FROM council_member WHERE run = ?1", [run])?;
    {
        let mut ins = tx.prepare(
            "INSERT INTO council_member(run, id, role, provider, model, effort, weight, required)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for m in members {
            ins.execute(params![run, m.id, m.role, m.provider, m.model, m.effort, m.weight, m.required])?;
        }
    }
    journal(&tx, run, "council", &format!("saved {} member(s)", members.len()))?;
    tx.commit()?;
    Ok(())
}

pub fn members(conn: &Connection, run: i64) -> Result<Vec<Member>> {
    let mut st = conn.prepare(
        "SELECT id, role, provider, model, effort, weight, required FROM council_member WHERE run = ?1 ORDER BY id",
    )?;
    let rows = st.query_map([run], |r| {
        Ok(Member {
            id: r.get(0)?,
            role: r.get(1)?,
            provider: r.get(2)?,
            model: r.get(3)?,
            effort: r.get(4)?,
            weight: r.get(5)?,
            required: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// True when the run has a saved council, so Finish needs its `pass`.
pub fn configured(conn: &Connection, run: i64) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM council_member WHERE run = ?1)", [run], |r| r.get(0))?)
}

/// Digest of named evidence blobs: `name<TAB>sha256(bytes)` lines in name order, hashed.
/// Rejects names containing tabs or newlines and duplicate names.
pub fn evidence_digest(evidence: &[(&str, &[u8])], hash_fn: HashFn) -> Result<String> {
    let mut sorted: Vec<&(&str, &[u8])> = evidence.iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut lines = String::with_capacity(sorted.len() * 80);
    let mut prev: Option<&str> = None;
    for (name, bytes) in sorted {
        if name.contains('\t') || name.contains('\n') || name.contains('\r') {
            bail!("Evidence name {name:?} must not contain tabs or newlines");
        }
        if prev == Some(*name) {
            bail!("Evidence name {name:?} is listed twice");
        }
        prev = Some(*name);
        lines.push_str(name);
        lines.push('\t');
        lines.push_str(&hash_fn(bytes));
        lines.push('\n');
    }
    Ok(hash_fn(lines.as_bytes()))
}

/// Fixes a review package for the candidate commit and makes it the run's current package.
/// Building the same content again returns the same package.
pub fn build_package(
    conn: &Connection,
    run: i64,
    commit_sha: &str,
    diff_summary: &str,
    evidence: &[(&str, &[u8])],
    hash_fn: HashFn,
) -> Result<Package> {
    valid_commit(commit_sha)?;
    let evidence_digest = evidence_digest(evidence, hash_fn)?;
    let content = format!(
        "entomatica-council-package/1\nrun {run}\ncommit {commit_sha}\nevidence {evidence_digest}\n\n{diff_summary}"
    );
    let digest = hash_fn(content.as_bytes());
    let at = now_secs();
    let tx = immediate_tx(conn)?;
    if !configured(&tx, run)? {
        bail!("Run {run} has no saved council");
    }
    tx.execute(
        "INSERT OR IGNORE INTO council_package(digest, run, commit_sha, diff_summary, evidence_digest, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![digest, run, commit_sha, diff_summary, evidence_digest, at],
    )?;
    tx.execute(
        "INSERT INTO council_current(run, digest) VALUES (?1, ?2)
         ON CONFLICT(run) DO UPDATE SET digest = excluded.digest",
        params![run, digest],
    )?;
    journal(&tx, run, "council", &format!("package {} at {}", short(&digest), short(commit_sha)))?;
    let pkg = package(&tx, &digest)?.context("package vanished")?;
    tx.commit()?;
    Ok(pkg)
}

pub fn package(conn: &Connection, digest: &str) -> Result<Option<Package>> {
    Ok(conn
        .query_row(
            "SELECT digest, run, commit_sha, diff_summary, evidence_digest, at FROM council_package WHERE digest = ?1",
            [digest],
            |r| {
                Ok(Package {
                    digest: r.get(0)?,
                    run: r.get(1)?,
                    commit_sha: r.get(2)?,
                    diff_summary: r.get(3)?,
                    evidence_digest: r.get(4)?,
                    at: r.get(5)?,
                })
            },
        )
        .optional()?)
}

pub fn current_package(conn: &Connection, run: i64) -> Result<Option<Package>> {
    let digest: Option<String> =
        conn.query_row("SELECT digest FROM council_current WHERE run = ?1", [run], |r| r.get(0)).optional()?;
    match digest {
        Some(d) => package(conn, &d),
        None => Ok(None),
    }
}

/// Records one member's independent judgment of the current package.
pub fn judge(conn: &Connection, run: i64, member: &str, package_digest: &str, verdict: Verdict, rationale: &str) -> Result<()> {
    if rationale.trim().is_empty() {
        bail!("A judgment needs a rationale");
    }
    let tx = immediate_tx(conn)?;
    if !members(&tx, run)?.iter().any(|m| m.id == member) {
        bail!("{member:?} is not a member of run {run}'s council");
    }
    let current = current_package(&tx, run)?.with_context(|| format!("Run {run} has no review package"))?;
    if current.digest != package_digest {
        bail!(
            "Stale package: the judgment is for {}, the current package is {}; review the current package",
            short(package_digest),
            short(&current.digest)
        );
    }
    let done = tx.execute(
        "INSERT OR IGNORE INTO council_judgment(run, member, package_digest, verdict, rationale, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![run, member, package_digest, verdict.as_str(), rationale.trim(), now_secs()],
    )?;
    if done == 0 {
        bail!("{member} already judged package {}", short(package_digest));
    }
    journal(&tx, run, "council", &format!("judge {member} {} on {}", verdict.as_str(), short(package_digest)))?;
    tx.commit()?;
    Ok(())
}

/// Robert's explicit override of a `fail` or `concerns` outcome, for one exact package.
pub fn override_verdict(conn: &Connection, run: i64, caller: Option<i64>, package_digest: &str, reason: &str) -> Result<()> {
    if let Some(card) = caller {
        bail!("Only Robert overrides a council; card {card} cannot");
    }
    if reason.trim().is_empty() {
        bail!("An override needs a reason");
    }
    let tx = immediate_tx(conn)?;
    let current = current_package(&tx, run)?.with_context(|| format!("Run {run} has no review package"))?;
    if current.digest != package_digest {
        bail!("Stale package: overrides apply only to the current package {}", short(&current.digest));
    }
    let outcome = reconcile(&tx, run)?;
    if outcome.overridden {
        bail!("Package {} already has an override", short(package_digest));
    }
    match outcome.verdict {
        Some(Verdict::Fail | Verdict::Concerns) => {}
        Some(Verdict::Pass) => bail!("Package {} already passed; nothing to override", short(package_digest)),
        None => bail!("Package {} is still pending; wait for required members before overriding", short(package_digest)),
    }
    let done = tx.execute(
        "INSERT OR IGNORE INTO council_override(run, package_digest, reason, at) VALUES (?1, ?2, ?3, ?4)",
        params![run, package_digest, reason.trim(), now_secs()],
    )?;
    if done == 0 {
        bail!("Package {} already has an override", short(package_digest));
    }
    journal(&tx, run, "council", &format!("override {}: {}", short(package_digest), reason.trim()))?;
    tx.commit()?;
    Ok(())
}

fn short(d: &str) -> &str {
    &d[..d.len().min(12)]
}

/// The deterministic reconciliation of the current package (see the module notes).
pub fn reconcile(conn: &Connection, run: i64) -> Result<Outcome> {
    let members = members(conn, run)?;
    let mut out = Outcome {
        verdict: None,
        package_digest: None,
        commit_sha: None,
        overridden: false,
        pending: Vec::new(),
        reasons: Vec::new(),
        pass_weight: 0,
        total_weight: members.iter().fold(0u32, |acc, m| acc.saturating_add(m.weight)),
        judgments: Vec::new(),
    };
    let Some(pkg) = current_package(conn, run)? else {
        out.reasons.push("no review package yet".into());
        return Ok(out);
    };
    {
        let mut st = conn.prepare(
            "SELECT member, package_digest, verdict, rationale, at FROM council_judgment
             WHERE run = ?1 AND package_digest = ?2 ORDER BY member",
        )?;
        let rows = st.query_map(params![run, pkg.digest], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
        })?;
        for row in rows {
            let (member, package_digest, verdict, rationale, at) = row?;
            out.judgments.push(Judgment { member, package_digest, verdict: Verdict::parse(&verdict)?, rationale, at });
        }
    }
    let (mut fail, mut blocking, mut optional) = (false, false, false);
    for m in &members {
        match out.judgments.iter().find(|j| j.member == m.id) {
            None if m.required => out.pending.push(m.id.clone()),
            None => {}
            Some(j) => match j.verdict {
                Verdict::Pass => out.pass_weight = out.pass_weight.saturating_add(m.weight),
                Verdict::Fail => {
                    fail = true;
                    out.reasons.push(format!("{} failed: {}", m.id, j.rationale));
                }
                Verdict::Concerns => {
                    if m.required {
                        blocking = true;
                    } else {
                        optional = true;
                    }
                    out.reasons.push(format!(
                        "{} raised {}concerns: {}",
                        m.id,
                        if m.required { "blocking " } else { "non-blocking " },
                        j.rationale
                    ));
                }
            },
        }
    }
    out.package_digest = Some(pkg.digest.clone());
    out.commit_sha = Some(pkg.commit_sha);
    if !out.pending.is_empty() {
        out.reasons.insert(0, format!("waiting for required member(s): {}", out.pending.join(", ")));
        return Ok(out);
    }
    let verdict = if fail || blocking {
        Verdict::Fail
    } else if optional {
        Verdict::Concerns
    } else {
        Verdict::Pass
    };
    if verdict != Verdict::Pass {
        let reason: Option<String> = conn
            .query_row(
                "SELECT reason FROM council_override WHERE run = ?1 AND package_digest = ?2",
                params![run, pkg.digest],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(reason) = reason {
            out.overridden = true;
            out.reasons.push(format!("overridden by Robert ({}): {reason}", verdict.as_str()));
            out.verdict = Some(Verdict::Pass);
            return Ok(out);
        }
    }
    out.verdict = Some(verdict);
    Ok(out)
}

/// Visible, read-only task specs for each member that has not yet judged the current package.
pub fn member_task_specs(conn: &Connection, run: i64) -> Result<Vec<MemberTask>> {
    let pkg = current_package(conn, run)?.with_context(|| format!("Run {run} has no review package"))?;
    let judged: Vec<String> = {
        let mut st = conn.prepare("SELECT member FROM council_judgment WHERE run = ?1 AND package_digest = ?2")?;
        let rows = st.query_map(params![run, pkg.digest], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(members(conn, run)?
        .into_iter()
        .filter(|m| !judged.contains(&m.id))
        .map(|m| MemberTask {
            prompt: member_prompt(&pkg, &m),
            member: m.id,
            role: m.role,
            provider: m.provider,
            model: m.model,
            effort: m.effort,
            permission: "plan",
            visible: true,
            package_digest: pkg.digest.clone(),
            commit_sha: pkg.commit_sha.clone(),
        })
        .collect())
}

/// The member's prompt: the package and nothing else (no peer judgments), read-only.
pub fn member_prompt(pkg: &Package, m: &Member) -> String {
    format!(
        "You are council member {id} ({role}) reviewing run {run}. Review read-only: do not edit files, \
         commit, push, merge or open cards.\n\nPackage: {digest}\nCandidate commit: {commit}\nEvidence digest: {ev}\n\n\
         Diff summary:\n{diff}\n\nReply with exactly these lines:\nPACKAGE: {digest}\nVERDICT: pass | concerns | fail\n\
         RATIONALE: <one paragraph citing commits, files or check names>\n",
        id = m.id,
        role = m.role,
        run = pkg.run,
        digest = pkg.digest,
        commit = pkg.commit_sha,
        ev = pkg.evidence_digest,
        diff = pkg.diff_summary.trim(),
    )
}
