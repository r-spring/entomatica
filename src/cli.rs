use crate::board::{delegation, Asked, Board, Fields, Taken, Task, PLACES, TURN_TEXT};
use crate::provider::{Shown, PERMISSIONS, PROVIDERS};
use crate::session::Program;
use crate::util::cli::emit;
use crate::util::fsx::{read_capped, read_regular_utf8_capped};
use crate::util::path::{forward, is_symlink_or_reparse, is_unc_path, norm_key, path_inside};
use crate::util::redact::zeroize_string;
use crate::util::text::{json_str, strip_bom};
use crate::util::time::{now_i64, now_u64};
use crate::{
    activity, agents, alike, attach, chat, claim, codex_panel, conflicts, context_store, deliver,
    discover, doctor, faults, fence, finish, follow, grok_panel, handoff, helper, history, hold,
    home, hooks, horizon, import_entomatical, limits, look as parts, models, panel, plans, pr,
    profiles, program, prompts, provider, prune, recall, refine, review, schedule, search_index,
    session, setup, subagent_hooks, transcripts, usage, vault, view,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const STRIP_WIDTH: i64 = 300;
const STRIP_BUCKETS: usize = 12;
const MAX_TEXT_FILE_BYTES: usize = 4 << 20;
const FENCE_MAX_BYTES: usize = 1 << 20;
const HORIZON_READONLY: [&str; 8] = [
    "status", "brief", "insights", "pending", "control", "suggest", "advise", "preview",
];
const FIELDS: [&str; 16] = [
    "prompt", "prompt-file", "provider", "model", "effort", "account",
    "permission", "ultracode", "place", "parent", "after", "check",
    "agy-planner", "agy-planner-effort", "agy-executor", "agy-executor-effort",
];
const POLICY_PREFS: [&str; 16] = [
    "ui.auto_delegate", "ui.auto_delegate_limits", "ui.strict_models", "ui.check_timeout_secs",
    "ui.repeat_stop_after", "ui.bypass_guard", "ui.finish-push", "ui.finish-conflicts",
    "ui.prune-worktree-on-finish", "ui.new-task", "ui.pr-tackle", "ui.carry-permission",
    "ui.limits.strict", "ui.codex.wsl", "ui.retention_days", "ui.horizon",
];

const HELP: &str = "\
Entomatica   |   a board of interactive agent sessions that needs no editor
  entomatica [--project DIR] COMMAND

Board
  init [LIMIT] | setup [DIR] [--remote URL] [--no-board] [--json] | trust | limit N
  list [--json] | boards [--json] | watch | follow [--events N] | doctor [--json] | report [--json]
  addons describe | addons inspect < manifest.json | addons list | addons install DIR | addons link DIR
  addons enable ID [--grant CAP]... [--all-boards | --board BOARD_ID] [--auto-start] [--keep RETENTION]
  addons disable ID | start ID | stop ID | grants [ID] | status [ID] | revoke ID | purge-data ID | uninstall ID [--delete-data] | bus
  measure describe | fields | status | pause | resume | stop | delete | export [--events]
  measure start --provider P ... [--read-transcripts] [--count-starts] [--allow-unreviewed] [--keep 7|30|90]
  measure tag ID TAG | measure verdict ID pass|partial|rejected|withdrawn
  deliver --every N | show ID [--json] | agents ID [AGENT] [--json] | processes ID [--all] [--json] | reference ID [STAMP]
  search WORDS [--n N] [--done] [--files A,B] [--no-deleted] [--json [--docs]]
  errors [--n N] [--json|--clear] | events [ID] [--from N] | events --ids A,B,C [--limit N] [--json] | wait [--ids A,B] [--after N] [--timeout S]
  prompts [--json] | prompts save --name N (--prompt T|--prompt-file F) [--description D] [--context none|tasks|workspace] [--id ID] [--on|--off]
  prompts build ID [--subject T|--subject-file F] [--json] | prompts delete ID
  handoffs [--json] | handoffs --show NAME [--json] | handoffs archive NAME
  discover [--json] | dismiss SESSION_ID | prune [--days N] [--dry-run] [--json]
  park [--confirm TOK] [--json] | sweep [--confirm TOK] [--allow-unmerged] [--json]
  focus ID | rename ID TITLE | status-line [ID] [--json] | import-entomatical [--dry-run] [--open-only] [--no-worktrees] [--allow-bypass] [--limit N] [--json]

Tasks
  add [OPTIONS] [TITLE] | edit ID [--title T] [OPTIONS]
      --worktree --start --untitled --plan-first --handoff NAME (add only)
      --prompt T|--prompt-file F --provider claude|codex|grok|antigravity --model M --effort E --account A
      --goal|--no-goal --swarm|--no-swarm --agy-planner M --agy-planner-effort E --agy-executor M --agy-executor-effort E --no-agy-orchestrator
      --permission ask|edits|auto|bypass|plan --ultracode on|off --place terminal|held|panel --parent ID --after A,B ('' clears)
      --check CMD --check-preset NAME --no-checks --allow-unlisted (user only) --deliver N (edit, user only)
  deliver ID [--due|--anyway] | done ID [--pass|--miss] [--evidence T] | requeue ID [--fresh]
  resolve ID | handoff ID | close ID | delete ID | changes ID [--json]
  conflicts [--json] | prepare-resolve ID [--json] | sync-main ID [--json]
  continue ID [--handoff NAME|--no-handoff] [--next [--check]|--account A] [--provider P] [--model M] [--effort E] [--permission PERM] [--place PLACE] [--prompt T|--prompt-file F] [--fallback-model]
  check ID [--timeout N] [--pause] | check --catalogue [--json]
  finish ID [--push] [--pr-on-reject] [--stop] [--kill-helpers] [--keep-worktree] [--verbose] [--check-timeout N] [--message T] [--skip-checks] [--pass|--miss] [--evidence T] [--pause]
  merge ID [--pass|--miss] [--evidence T] | discard ID [--force] [--pass|--miss] [--evidence T]
  delegate ID [--open N] [--total N] [--depth N] [--running N] | delegate ID --off
  schedule ID --after-reset|--at TIME|--cancel|--take | review diff|mark|note|notes|clear|task|evidence ID [OPTIONS]
  pr ... | issues [link ID N|unlink ID|...] | vault show|set|clear|upload ID [--again]|verify ID [--json]
  context obsidian scan|link|create|unlink ... | context asana workspaces|projects|tasks|link|unlink ...

Sessions, Models, Helpers, Accounts & Parity
  start ID|next [--detach] [--anyway] [--resume-prompt T|--resume-prompt-file F] [-- PROG ...] | run ID|next [--anyway] [-- PROG ...]
  consult --provider P [--model M] [--effort E] [--account A] [--permission PERM] (--prompt-file F|--prompt T) [--timeout S] [--keep] [TITLE]
      (from a session: opens a subtask, waits for its answer and prints it) | consult --again ID [--timeout S] [--keep]
  attach ID [--frames [--history N]] | type ID [--text T|--text-file F] [--key K]... [--enter] (held, or Claude panel --text T --enter)
  screen ID [--lines N] | stop ID | panel ID [--window PID] | send ID --text T|--text-file F | receive [ID]
  models [--provider P] [--json] | models sync [--provider P] [--account A]
  title ID [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]
  refine --draft-file F [--answers-file A] [--result-file R] [--provider P] [--account A] [--model M] [--effort E] [--pause]
  helpers list|show NAME|replay NAME|regression [--dir DIR] [--json]
  account list [--hidden] [--json] | account usage [--json] | account sync [--provider P [--account A]] [--fresh S] [--json]
  account new|restore NAME --provider P [--json] | account add NAME --provider P [--dir DIR]
  account remove NAME --provider P [--hide|--logout] | account login|logout --provider P [--account A] [--remote|--browser] [--pause]
  account move --provider P (--account A|--own) (--up|--down) | account limits [--json] | account limits forget --provider P [--account A]
  usage daily [--days N] [--json] | look [--set-file F|--reset] | look parts [--json] | look get ID | set ID V ... | unset ID ...
  pref [KEY [--value V|--value-file F|--clear]]
  chat post|read ... | claim|claim-tree|transfer|request-takeover|approve|deny ...
  subagent brief|gate|hooks|roles | profiles list|show|save|delete|verify|templates|apply|check ...
  plans list|preview|approve|run|archive|resolve-path|plan-first|dag ... | horizon (legacy; alias: ento-zon) ...

Example: entomatica init 3; entomatica add --worktree --provider claude --place held --prompt \"Review\" \"Nav\"; entomatica start next
Only run a program you trust. A worktree separates changes, it is not a sandbox.";

fn number(s: &str) -> Result<u32> { s.parse::<u32>().ok().filter(|&n| n > 0).context("Expected a positive integer") }
fn jstr<'a>(v: &'a Value, key: &str) -> &'a str { v[key].as_str().unwrap_or_default() }
fn raw_args(args: &[OsString]) -> Vec<String> { args.iter().map(|s| s.to_string_lossy().into_owned()).collect() }
fn caller_source(c: Option<u32>) -> String { c.map_or_else(|| "user".to_owned(), |s| format!("session #{s}")) }
fn check_enum(kind: &str, val: &str, allowed: &[&str]) -> Result<()> { ensure!(allowed.contains(&val), "Unknown {kind} {val}. Use one of: {}", allowed.join(", ")); Ok(()) }
fn print_pretty<T: Serialize>(v: &T) -> Result<()> { println!("{}", serde_json::to_string_pretty(v)?); Ok(()) }
fn parse_sub<'a>(args: &'a [OsString], usage: &str) -> Result<(&'a str, &'a [OsString])> {
    let (sub, rest) = args.split_first().with_context(|| format!("Use {usage}"))?;
    Ok((sub.to_str().context("Arguments must be text")?, rest))
}
fn json_fact(db: &Board, id: u32, key: &str) -> Result<Option<Value>> { Ok(db.fact(id, key)?.and_then(|t| serde_json::from_str::<Value>(&t).ok())) }
fn own_checked() -> Result<Option<u32>> {
    match env::var("ENTOMATICA_TASK") {
        Ok(v) => Ok(Some(v.trim().parse::<u32>().ok().filter(|&n| n > 0).with_context(|| format!("ENTOMATICA_TASK must be a positive integer, got {v:?}"))?)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e).context("Reading ENTOMATICA_TASK"),
    }
}
fn user_only(what: &str) -> Result<()> { ensure!(own_checked()?.is_none(), "Only the user {what}. From a session, leave a message with  entomatica send ID --text ..."); Ok(()) }
fn target(s: &str) -> Result<u32> { if s == "self" { own_checked()?.context("self works only inside a session this command started") } else { number(s) } }
fn read_stdin_capped(max: usize) -> Result<String> { let mut s = String::new(); io::stdin().lock().take(max as u64).read_to_string(&mut s)?; Ok(s) }
fn check_session_file_read(raw: &str, flag: &str) -> Result<()> {
    ensure!(!raw.trim().is_empty() && !raw.contains('\0'), "Invalid path for {flag}");
    let path = Path::new(raw);
    ensure!(!is_unc_path(path), "Remote UNC paths are not allowed for {flag}");
    if own_checked()?.is_some() {
        ensure!(!is_symlink_or_reparse(path), "Sessions cannot read symlinked files via {flag}");
        ensure!(!fence::is_secret_path(raw), "Sessions cannot read sensitive files via {flag}");
        if let Ok(canon) = fs::canonicalize(path) {
            ensure!(!fence::is_secret_path(&canon.to_string_lossy()), "Sessions cannot read sensitive files via {flag}");
            if let Ok(hd) = home::dir() { ensure!(!path_inside(&canon, &fs::canonicalize(&hd).unwrap_or(hd)), "Sessions cannot read files from the Entomatica home folder via {flag}"); }
        }
    }
    Ok(())
}
fn read_text_file_safe(raw: &str, flag: &str) -> Result<String> {
    check_session_file_read(raw, flag)?;
    let bytes = read_capped(Path::new(raw), MAX_TEXT_FILE_BYTES + 1).with_context(|| format!("Cannot read {raw}"))?;
    ensure!(bytes.len() <= MAX_TEXT_FILE_BYTES, "{raw} exceeds the 4 MiB safety limit");
    String::from_utf8(bytes).with_context(|| format!("{raw} is not valid UTF-8"))
}
pub(crate) fn safe_transcript_path(raw: &Path) -> Option<PathBuf> {
    if !raw.is_absolute() || is_unc_path(raw) || is_symlink_or_reparse(raw) { return None; }
    let canon = fs::canonicalize(raw).ok()?;
    if !canon.is_file() || fence::is_secret_path(&canon.to_string_lossy()) { return None; }
    Some(canon)
}
fn asana_client() -> Result<context_store::AsanaClient> {
    let src = context_store::TokenSource::default_sources();
    context_store::AsanaClient::new(context_store::resolve_asana_token(&src)?)
}
fn verdict_opts(o: &Opts) -> Result<(Option<&'static str>, Option<String>)> { Ok((horizon::parse_verdict_flags(o.has("pass"), o.has("miss"))?, o.get("evidence"))) }
fn parse_ask(o: &Opts) -> helper::Ask { helper::Ask { provider: o.get("provider"), account: o.get("account"), model: o.get("model"), effort: o.get("effort") } }
fn tombstones_pref(db: &Board) -> Result<discover::Tombstones> { Ok(db.pref("dismissed")?.map(|r| discover::Tombstones::parse_json_str(&r)).transpose()?.unwrap_or_default()) }

fn task_entries(db: &Board, tasks: Vec<Task>) -> Result<Vec<setup::TaskEntry>> {
    let adopted: HashSet<u32> = db.conn().prepare_cached("SELECT DISTINCT k.task FROM tickets k JOIN tasks t ON t.id = k.task AND t.attempt = k.attempt WHERE k.claimed IS NOT NULL")?
        .query_map([], |r| r.get::<_, u32>(0))?.collect::<rusqlite::Result<_>>()?;
    let (mut completing, mut cancelled) = (HashSet::new(), HashSet::new());
    let mut stmt = db.conn().prepare_cached("SELECT task, key, value FROM facts WHERE key IN ('completing', 'vault', 'cancelled')")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
        let (task_id, key, val) = row?;
        let trimmed = val.trim();
        let truthy = !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("false") && trimmed != "0";
        match key.as_str() {
            "completing" if truthy => { completing.insert(task_id); }
            "vault" if serde_json::from_str::<Value>(trimmed).is_ok_and(|v| v["state"].as_str() == Some("uploading")) => { completing.insert(task_id); }
            "cancelled" if truthy => { cancelled.insert(task_id); }
            _ => {}
        }
    }
    Ok(tasks.into_iter().map(|t| setup::TaskEntry {
        adopted: adopted.contains(&t.id),
        completing: t.state == "completing" || completing.contains(&t.id),
        cancelled: t.state == "cancelled" || cancelled.contains(&t.id),
        worktree: t.isolated.then(|| session::folder(&db.project, t.id)),
        branch: t.isolated.then(|| format!("entomatica/{}", t.id)),
        id: t.id, title: t.title, state: t.state, group: t.group.to_owned(), place: t.place,
        isolated: t.isolated, pid: t.pid, held: t.held, session: t.session, updated_at: t.updated,
    }).collect())
}

fn subagent_git_dir(proj: &Path, stdin: &str) -> PathBuf {
    let Some(cwd_str) = serde_json::from_str::<Value>(stdin).ok().and_then(|e| json_str(&e, "cwd").map(str::to_owned)) else { return proj.to_path_buf() };
    let (Ok(pr), Ok(cr)) = (fs::canonicalize(proj), fs::canonicalize(Path::new(&cwd_str))) else { return proj.to_path_buf() };
    if !cr.is_dir() { return proj.to_path_buf(); }
    if path_inside(&cr, &pr) { return cr; }
    let common = |b: &Path| {
        let raw = session::read_git(b, &["rev-parse", "--git-common-dir"]).ok()?;
        let p = Path::new(raw.trim());
        fs::canonicalize(if p.is_absolute() { p.to_path_buf() } else { b.join(p) }).ok().map(|c| norm_key(&c))
    };
    if common(&pr).is_some_and(|a| common(&cr).as_deref() == Some(a.as_str())) { cr } else { proj.to_path_buf() }
}

struct Opts { values: Vec<(String, String)>, switches: Vec<String>, rest: Vec<String>, tail: Option<Vec<OsString>> }

impl Opts {
    fn parse(args: &[OsString], valued: &[&str], switches: &[&str]) -> Result<Self> {
        Self::parse_inner(args, valued, switches, false)
    }
    fn parse_with_tail(args: &[OsString], valued: &[&str], switches: &[&str]) -> Result<Self> {
        Self::parse_inner(args, valued, switches, true)
    }
    fn parse_inner(args: &[OsString], valued: &[&str], switches: &[&str], capture_tail: bool) -> Result<Self> {
        let (mut out, mut i) = (Self { values: Vec::new(), switches: Vec::new(), rest: Vec::new(), tail: None }, 0);
        while i < args.len() {
            if args[i] == "--" {
                if capture_tail {
                    out.tail = Some(args[i + 1..].to_vec());
                } else {
                    for raw in &args[i + 1..] {
                        out.rest.push(raw.to_str().context("Arguments must be text")?.to_owned());
                    }
                }
                break;
            }
            let arg = args[i].to_str().context("Arguments must be text")?;
            if let Some(raw) = arg.strip_prefix("--") {
                let (name, inline) = raw.split_once('=').map_or((raw, None), |(k, v)| (k, Some(v)));
                if valued.contains(&name) {
                    let val = match inline {
                        Some(v) => v,
                        None => { i += 1; args.get(i).with_context(|| format!("--{name} needs a value"))?.to_str().context("Arguments must be text")? }
                    };
                    out.values.push((name.to_owned(), val.to_owned()));
                } else if switches.contains(&name) {
                    ensure!(inline.is_none(), "--{name} does not take a value");
                    out.switches.push(name.to_owned());
                } else { bail!("Unknown option --{name}. Run entomatica --help"); }
            } else { out.rest.push(arg.to_owned()); }
            i += 1;
        }
        Ok(out)
    }
    fn parse_empty(args: &[OsString], valued: &[&str], switches: &[&str], usage: &str) -> Result<Self> {
        let o = Self::parse(args, valued, switches)?;
        ensure!(o.rest.is_empty(), "Use {usage}");
        Ok(o)
    }
    fn parse_id(args: &[OsString], valued: &[&str], switches: &[&str], usage: &str) -> Result<(Self, u32)> {
        let o = Self::parse(args, valued, switches)?;
        let id = target(o.one(usage)?)?;
        Ok((o, id))
    }
    fn rest_strs(&self) -> Vec<&str> { self.rest.iter().map(String::as_str).collect() }
    fn get(&self, name: &str) -> Option<String> { self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone()) }
    fn req(&self, name: &str, msg: &str) -> Result<String> { self.get(name).with_context(|| msg.to_owned()) }
    fn all(&self, name: &str) -> Vec<String> { self.values.iter().filter(|(n, _)| n == name).map(|(_, v)| v.clone()).collect() }
    fn has(&self, name: &str) -> bool { self.switches.iter().any(|s| s == name) }
    fn given(&self, name: &str) -> bool { self.has(name) || self.values.iter().any(|(n, _)| n == name) }
    fn exclusive(&self, a: &str, b: &str, msg: &str) -> Result<()> { ensure!(!(self.given(a) && self.given(b)), "{msg}"); Ok(()) }
    fn opt_u32(&self, name: &str) -> Result<Option<u32>> { self.get(name).map(|v| number(&v)).transpose() }
    fn opt_num<T: FromStr>(&self, name: &str, err: &str) -> Result<Option<T>> { self.get(name).map(|v| v.trim().parse::<T>().ok().with_context(|| err.to_owned())).transpose() }
    fn opt_parse<T: FromStr>(&self, name: &str) -> Result<Option<T>> where T::Err: std::error::Error + Send + Sync + 'static { self.get(name).map(|v| Ok(v.parse::<T>()?)).transpose() }
    fn opt_enum(&self, name: &str, allowed: &[&str], kind: &str, allow_empty: bool) -> Result<Option<String>> {
        let Some(val) = self.get(name) else { return Ok(None) };
        if !allow_empty || !val.is_empty() { check_enum(kind, &val, allowed)?; }
        Ok(Some(val))
    }
    fn opt_csv(&self, name: &str) -> Option<Vec<String>> { self.get(name).map(|s| s.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect()) }
    fn text(&self, name: &str) -> Result<Option<String>> {
        let file = format!("{name}-file");
        match (self.get(name), self.get(&file)) {
            (Some(_), Some(_)) => bail!("Use --{name} or --{file}, not both"),
            (Some(t), None) => Ok(Some(t)),
            (None, Some(p)) => Ok(Some(strip_bom(&read_text_file_safe(&p, &format!("--{file}"))?).to_owned())),
            (None, None) => Ok(None),
        }
    }
    fn one(&self, usage: &str) -> Result<&str> { ensure!(self.rest.len() == 1, "Use {usage}"); Ok(&self.rest[0]) }
    fn fields_checked(&self, db: &mut Board, existing: Option<u32>) -> Result<Fields> {
        let presets = self.all("check-preset");
        ensure!(presets.is_empty() || !self.has("no-checks"), "Use --check-preset or --no-checks, not both");
        if !presets.is_empty() { ensure!(own_checked()?.is_none(), "Only the user sets a task's checks. Say in the task's prompt what its work must pass"); }
        let mode_flag = |on: &str, off: &str| -> Result<Option<bool>> {
            match (self.has(on), self.has(off)) {
                (true, true) => bail!("Use --{on} or --{off}, not both"),
                (true, false) => Ok(Some(true)), (false, true) => Ok(Some(false)), (false, false) => Ok(None),
            }
        };
        let (goal_mode, swarm_mode) = (mode_flag("goal", "no-goal")?, mode_flag("swarm", "no-swarm")?);
        let orch_given = [("planner", self.get("agy-planner")), ("plannerEffort", self.get("agy-planner-effort")), ("executor", self.get("agy-executor")), ("executorEffort", self.get("agy-executor-effort"))];
        let any_orch = orch_given.iter().any(|(_, v)| v.is_some());
        ensure!(!(any_orch && self.has("no-agy-orchestrator")), "Use --agy-planner/--agy-executor options or --no-agy-orchestrator, not both");
        let agy_orchestrator = if self.has("no-agy-orchestrator") {
            Some(None)
        } else if any_orch {
            let mut map = match existing {
                Some(id) => db.task(id)?.agy_orchestrator.and_then(|v| v.as_object().cloned()).unwrap_or_default(),
                None => serde_json::Map::new(),
            };
            for (k, v) in orch_given {
                if let Some(s) = v {
                    if existing.is_some() && s.trim().is_empty() { map.remove(k); } else { map.insert(k.to_owned(), Value::String(s)); }
                }
            }
            Some(models::normalize_agy_orchestrator(&Value::Object(map))?)
        } else { None };
        let mut f = Fields {
            prompt: self.text("prompt")?, provider: self.opt_enum("provider", &PROVIDERS, "provider", true)?,
            model: self.get("model"), effort: self.get("effort"), account: self.get("account"),
            permission: self.opt_enum("permission", &PERMISSIONS, "permission", true)?,
            ultracode: self.get("ultracode"), place: self.get("place"),
            parent: self.get("parent").map(|p| target(&p)).transpose()?,
            after: self.opt_csv("after").map(|l| l.iter().map(|id| target(id)).collect::<Result<Vec<_>>>()).transpose()?,
            checks: match (self.all("check"), self.has("no-checks")) {
                (g, true) if !g.is_empty() => bail!("Use --check or --no-checks, not both"),
                (_, true) => Some(Vec::new()),
                (g, false) if g.is_empty() => None,
                (g, false) => Some(g),
            },
            source: None, opener: None, goal_mode, swarm_mode, agy_orchestrator,
        };
        ensure!(f.checks.is_none() || own_checked()?.is_none(), "Only the user sets a task's checks. Say in the task's prompt what its work must pass");
        if f.ultracode.is_some() { user_only("turns Ultracode on or off for a task")?; }
        if let (Some(me), Some(p)) = (own_checked()?, f.permission.as_deref()) {
            let mine = db.task(me).map(|t| t.permission).unwrap_or_default();
            ensure!(p != "bypass" || mine == "bypass", "Only the user can let a task skip permission checks");
            ensure!(!delegation::widens(p, &mine),
                "Only the user can give a task a wider permission than this session's own task has, which is {}",
                if mine.is_empty() { "the provider's own default" } else { mine.as_str() });
        }
        if !presets.is_empty() {
            let extra = preset_commands(&db.project, &presets)?;
            let mut base = match (f.checks.take(), existing) { (Some(l), _) => l, (None, Some(id)) => finish::commands(db, id)?, (None, None) => Vec::new() };
            base.extend(extra);
            f.checks = Some(base);
        }
        Ok(f)
    }
}

fn project(named: Option<PathBuf>, creating: bool) -> Result<PathBuf> {
    let here = env::current_dir()?;
    let root = match named {
        Some(dir) => dir,
        None if creating => here,
        None => env::var_os("ENTOMATICA_PROJECT").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
            here.ancestors().find(|d| d.join(".entomatica").join("board.sqlite3").is_file()).map(Path::to_path_buf).unwrap_or(here)
        }),
    };
    let proj = root.canonicalize().context("Cannot open project directory")?;
    ensure!(proj.is_dir(), "Choose a project directory");
    Ok(proj)
}

fn planned_task(db: &mut Board, mut task: Task, shown: Shown, resume_prompt: Option<&str>) -> Result<(provider::Plan, u32)> {
    home::require(db)?;
    let id = task.id;
    ensure!(task.state == "queued", "Task #{id} is {}. Only a queued task can start", task.state);
    if session::forget_unbegun(db, &task)? { task.session.clear(); }
    task.attempt += 1;
    task.prompt = db.opening(id, task.attempt, &task.prompt)?;
    if task.attempt == 1 || task.session.is_empty() {
        if let Some(link) = db.fact(id, "context")?.and_then(|r| serde_json::from_str::<context_store::ContextLink>(&r).ok()) {
            let (lbl, res) = match link {
                context_store::ContextLink::Obsidian { folder, note, .. } => ("Obsidian", context_store::obsidian_prompt_context(&context_store::ObsidianLink { folder, note }, None).map(|c| c.block)),
                context_store::ContextLink::Asana { task_gid, .. } => ("Asana", asana_client().and_then(|c| c.task_context(&task_gid, None)).map(|c| c.block)),
            };
            match res { Ok(b) => task.prompt = context_store::inject_context(&task.prompt, &b), Err(e) => eprintln!("{lbl} context warning for #{id}: {e:#}") }
        }
        if let Some(n) = db.fact(id, "issue")?.and_then(|s| s.trim().parse::<u64>().ok()).filter(|&n| n > 0) {
            match pr::issue_prompt_context(&db.project, n) {
                Ok(b) => task.prompt = context_store::inject_context(&task.prompt, &b),
                Err(e) => eprintln!("GitHub issue context warning for #{id}: {e:#}"),
            }
        }
    }
    let (runs, note) = models::started_checked(db, &task, db.fact(task.id, "allow_unlisted")?.as_deref() == Some("1"))?;
    if let Some(n) = note { eprintln!("{n}"); }
    task.model = runs;
    Ok((provider::plan_with_resume(db, &task, shown, resume_prompt)?, task.attempt))
}

fn begin_task(db: &mut Board, task: &Task, detach: bool, tail: Option<Vec<OsString>>, resume_prompt: Option<&str>) -> Result<u8> {
    let id = task.id;
    horizon::observe_started_warn(db, id);
    if resume_prompt.is_some() && task.place == "panel" {
        bail!("Task #{id} opens in a panel; --resume-prompt applies to terminal and held sessions");
    }
    match (tail, task.place.as_str()) {
        (Some(_), "panel") => bail!("Task #{id} opens in its provider's panel, which starts the provider itself. Leave out the program, or change where it opens with  entomatica edit {id} --place held"),
        (Some(tail), _) => {
            user_only("runs an arbitrary program with -- PROGRAM")?;
            home::require(db)?;
            let (name, rest) = tail.split_first().context("Name the program after --")?;
            let args = rest.iter().map(|a| a.to_str().map(str::to_owned)).collect::<Option<Vec<_>>>().context("Arguments for a held session must be text")?;
            let program = program::find(name)?.to_str().context("The program's path must be text")?.to_owned();
            session::start(db, hold::Spec { id: Some(id), program, args, ..hold::Spec::default() }, detach)
        }
        (None, "panel") => { home::require(db)?; session::ticket(db, id) }
        (None, "terminal") if !detach => { let (p, a) = planned_task(db, task.clone(), Shown::Terminal, resume_prompt)?; session::run(db, Some(id), Program::Planned(p, a)) }
        (None, _) => {
            let (p, a) = planned_task(db, task.clone(), Shown::Held, resume_prompt)?;
            session::start(db, hold::Spec {
                id: Some(id), attempt: Some(a), program: p.program.to_str().context("The program's path must be text")?.to_owned(),
                args: p.args, env: p.env, unset: p.unset, session: p.session, ..hold::Spec::default()
            }, detach)
        }
    }
}

fn clear_task_env() -> ClearTaskEnv {
    let prev = env::var_os("ENTOMATICA_TASK");
    if prev.is_some() { env::remove_var("ENTOMATICA_TASK"); }
    ClearTaskEnv(prev)
}
struct ClearTaskEnv(Option<OsString>);
impl Drop for ClearTaskEnv { fn drop(&mut self) { if let Some(v) = self.0.take() { env::set_var("ENTOMATICA_TASK", v); } } }

fn check_launch_guards(db: &mut Board, task: &Task, anyway: bool) -> Result<()> {
    let strict = limits::rules::switched_on(db.pref(limits::rules::STRICT_PREF)?.as_deref());
    if let Some(why) = limits::refusal(task.id, &task.provider, &task.account, strict, anyway) { bail!("{why}"); }
    if let Some(a) = profiles::load_board_profiles(&db.project)?.task_profiles.get(&task.id) {
        profiles::check_start(&home::dir()?, &a.snapshot, &task.provider, vault::sha256_hex)?;
    }
    Ok(())
}
fn delegated_start_task(db: &mut Board, me: u32, task: &Task) -> Result<u8> {
    let id = task.id;
    db.acting(me, id, "starts a task")?;
    ensure!(task.state == "queued", "Task #{id} is {}. Only a queued task can start", task.state);
    // The limits of a grant count the cards opened under it, and no other.
    let holder = if db.below(me, id)? { let h = db.under_grant(me)?.unwrap_or(me); db.may_run(h)?; Some(h) } else { None };
    horizon::observe_started_warn(db, id);
    let res = if task.place == "panel" { home::require(db).and_then(|()| session::ticket(db, id)) } else {
        (|| -> Result<u8> {
            // Plan with ENTOMATICA_TASK intact so home::require enforces RC-01 trust checks.
            let (p, a) = planned_task(db, task.clone(), Shown::Held, None)?;
            let spec = hold::Spec { id: Some(id), attempt: Some(a), delegation_holder: holder, program: p.program.to_str().context("The program's path must be text")?.to_owned(), args: p.args, env: p.env, unset: p.unset, session: p.session, ..hold::Spec::default() };
            // Clear ENTOMATICA_TASK only while spawning the trusted __hold subprocess so direct __hold invocations stay blocked.
            let _clear = clear_task_env();
            session::start(db, spec, true)
        })()
    };
    let outcome = started(db, Some(id), res);
    if outcome.is_ok() {
        let at = if task.place == "panel" { "for its provider's panel" } else { "held" };
        db.acted(me, id, &format!("Started #{id}, {at}"), &format!("Started by #{me}{}, {at}", if holder.is_some() { " under its delegation" } else { "" }))?;
    }
    outcome
}
fn limits_said(g: &Value) -> String {
    let (n, u) = (|k: &str| g[k].as_u64().unwrap_or(0), |k: &str| g["used"][k].as_u64().unwrap_or(0));
    format!("{} open at once ({} open now), {} in all ({} opened), {} level{} deep, {} running at once ({} running now)",
        n("open"), u("open"), n("total"), u("total"), n("depth"), if n("depth") == 1 { "" } else { "s" }, n("running"), u("running"))
}
fn started(db: &mut Board, id: Option<u32>, outcome: Result<u8>) -> Result<u8> { if let Err(e) = &outcome { faults::note(db, "start", id, "", &format!("{e:#}")); } outcome }
fn leave(db: &mut Board, id: u32, text: &str) -> Result<()> { println!("{}", left_for(db, id, text)?); Ok(()) }
/// Leaves a message, and gives what became of it in words.
fn left_for(db: &mut Board, id: u32, text: &str) -> Result<String> {
    let caller = own_checked()?;
    let note = db.note(id, caller, text)?;
    db.record(id, "note", &note.to_string())?;
    let task = db.task(id)?;
    let at_prompt = match caller {
        None => task.attention != "asked",
        Some(_) => task.attention == "idle" && !db.turns(id, 1)?.last().is_some_and(|t| hooks::asks(&t.reply) || t.reply.chars().count() > TURN_TEXT),
    };
    if task.held && at_prompt && attach::type_in(db, id, text.trim_end(), &[], true).is_ok() { db.note_delivered(note)?; return Ok(format!("Typed into #{id}")); }
    Ok(if task.attention == "asked" { format!("Left for #{id}, which is waiting for an answer from you. It reads the message with  entomatica receive") }
    else { format!("Left for #{id}. Its session reads it with  entomatica receive") })
}
fn handoff_left(db: &Board, id: u32) {
    let Ok(p) = db.conn().query_row("SELECT prompt FROM tasks WHERE id=?1", [id], |r| r.get::<_, String>(0)) else { return };
    if let Some(d) = handoff::of_prompt(&p).and_then(|s| handoff::named(&db.project, &s).ok()) {
        println!("It started from docs/handoffs/{}. Move that out of the list with  entomatica handoffs archive {}", d.name, d.name);
    }
}
fn plan_ended(db: &Board, id: u32) {
    let Ok(Some(plan)) = db.fact(id, "plan.file") else { return };
    let open = db.facts("plan.file").unwrap_or_default().iter().any(|(other, of)| *of == plan && db.conn().query_row("SELECT 1 FROM tasks WHERE id=?1 AND state<>'done'", [*other], |_| Ok(())).is_ok());
    if open { return; }
    match plans::archive_plan(&db.project, &plan) {
        Ok(_) => println!("The last task of plan {plan} is done, so the plan moved to .entomatica/plans/archive."),
        Err(err) => eprintln!("Plan {plan} stays where it is: {err:#}"),
    }
}
fn span_str(secs: u64) -> String { match secs { s if s < 90 => format!("{s} s"), s if s < 5400 => format!("{} min", s / 60), s if s < 172_800 => format!("{} h", s / 3600), s => format!("{} days", s / 86_400) } }
pub(crate) fn ago(at: u64) -> String { format!("{} ago", span_str(now_u64().saturating_sub(at))) }
fn until(at: u64) -> String { match at.saturating_sub(now_u64()) { 0 => "now".to_owned(), s => format!("in {}", span_str(s)) } }
fn point_out_task(task: &Task) {
    if !matches!(task.state.as_str(), "starting" | "running" | "done") {
        if let Some(s) = limits::standing(&task.provider, &task.account) {
            eprintln!("Note: the sign-in #{} uses was seen at a limit {}: {}. #{} is not refused or moved. See  entomatica account limits", task.id, ago(s.at), view::clean(&s.text), task.id);
        }
    }
}
fn chosen(db: &mut Board, word: &str) -> Result<u32> {
    if word != "next" { return target(word); }
    db.next_ready()?.context("No queued task is ready to start. Nothing was started")
}
fn wait(db: &mut Board, ids: &[u32], after: Option<i64>, timeout: u64) -> Result<u8> {
    let mut over = !ids.is_empty();
    for &id in ids { over &= db.task(id)?.state == "done"; }
    let mut cursor = match after { Some(n) => n, None => db.last_event()? };
    // A year is as good as for ever, and is a time every system can count to.
    let (deadline, mut out, mut seen, mut hold_check) = (Instant::now() + Duration::from_secs(timeout.min(366 * 86_400)), io::stdout().lock(), None, Instant::now());
    loop {
        let ver = Some(db.data_version()?);
        if seen.is_none() || ver != seen || hold_check.elapsed() >= Duration::from_secs(2) {
            (seen, hold_check) = (ver, Instant::now());
            db.release_holds()?;
            let mut found = false;
            for e in db.events(None, cursor, 500)? {
                cursor = e.id;
                let settles = matches!((e.kind.as_str(), e.data.as_str()), ("state", "review" | "failed" | "done") | ("exit", _) | ("attention", "asked" | "idle"));
                if (ids.is_empty() || ids.contains(&e.task)) && settles { writeln!(out, "{}", serde_json::to_string(&e)?)?; found = true; }
            }
            if found { writeln!(out, "{{\"through\":{cursor}}}")?; return Ok(0); }
        }
        // Nothing more comes of tasks that are all done.
        if over { writeln!(out, "{{\"through\":{cursor}}}")?; return Ok(0); }
        if Instant::now() >= deadline { writeln!(out, "{{\"through\":{cursor}}}")?; return Ok(2); }
        thread::sleep(Duration::from_millis(500));
    }
}
fn parse_check_timeout(raw: Option<String>) -> Result<Option<u64>> { raw.map(|s| s.trim().parse::<u64>().ok().filter(|&n| (1..=86_400).contains(&n)).context("Use a timeout in seconds from 1 to 86400")).transpose() }
fn preset_commands(project: &Path, names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() { return Ok(Vec::new()); }
    let presets = finish::load_catalogue(project)?;
    names.iter().map(|n| presets.iter().find(|p| p.name == *n).map(|p| p.command.clone()).with_context(|| format!("No check preset named {n} in .entomatica/checks.json"))).collect()
}
fn paused(pause: bool, outcome: Result<u8>) -> Result<u8> {
    if !pause { return outcome; }
    let code = outcome.unwrap_or_else(|e| { eprintln!("Entomatica: {e:#}"); 1 });
    println!("\nPress Enter to close.");
    let _ = io::stdout().flush();
    let _ = io::stdin().lock().read_line(&mut String::new());
    Ok(code)
}
fn delegated_op(db: &mut Board, id: u32, act: &str, verb: &str, suffix: &str, f: impl FnOnce(&mut Board) -> Result<()>) -> Result<()> {
    let caller = own_checked()?;
    if let Some(me) = caller { db.delegator(me, id)?; db.acting(me, id, act)?; }
    f(db)?;
    if let Some(me) = caller { db.acted(me, id, &format!("{verb} #{id}{suffix}"), &format!("{verb} by #{me} under its delegation{suffix}"))?; }
    Ok(())
}

fn print_sign_in(row: &Value, accounts: &[home::Account]) {
    let (provider, own, asked) = (jstr(row, "provider"), row["default"] == true, row["asked"].as_u64().unwrap_or(0));
    let names: Vec<&str> = row["accounts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let name = match (own, names.is_empty()) { (true, true) => "its own sign-in".to_owned(), (true, false) => format!("its own sign-in, and {}", names.join(", ")), (false, _) => names.join(", ") };
    let who = match (row["signed_in"].as_bool(), jstr(row, "email"), jstr(row, "plan")) {
        _ if row["missing"] == true => "its program is not on this computer".to_owned(),
        _ if asked == 0 => "not asked yet".to_owned(),
        (Some(false), ..) => "nobody is signed in".to_owned(),
        (_, "", "") => if row["signed_in"] == true { "signed in" } else { "not known" }.to_owned(),
        (_, "", plan) => format!("signed in, {plan}"),
        (_, email, "") => email.to_owned(),
        (_, email, plan) => format!("{email}, {plan}"),
    };
    println!("{provider:<12} {name:<28} {}", view::clean(&who));
    let under = |line: String| println!("{:<41} {line}", "");
    for a in accounts.iter().filter(|a| a.provider == provider && names.contains(&a.name.as_str())) {
        under(format!("{}: {}{}", a.name, if a.dir.is_empty() { "the provider's default folder" } else { &a.dir }, if a.found { "  (found there)" } else { "" }));
    }
    let now = now_u64();
    let windows: Vec<String> = row["windows"].as_array().into_iter().flatten()
        .filter_map(|s| Some((serde_json::from_value::<usage::Window>(s.clone()).ok()?, s["runs_out"].as_u64())))
        .map(|(w, out)| format!("{} {}%{}{}", view::clean(&usage::label(&w)), w.used.round(),
            w.resets.filter(|&at| at > now).map(|at| format!(", starts again {}", until(at))).unwrap_or_default(),
            out.map(|at| format!(", runs out ~{}", history::when(at, now))).unwrap_or_default())).collect();
    if !windows.is_empty() { under(format!("{}   (read {})", windows.join("   "), ago(row["at"].as_u64().unwrap_or(0)))); }
    if !jstr(row, "error").is_empty() { under(format!("asked {}: {}", ago(asked), view::clean(jstr(row, "error")))); }
    if let Some(s) = limits::standing(provider, names.first().copied().filter(|_| !own).unwrap_or_default()) { under(format!("seen at a limit {}: {}", ago(s.at), view::clean(&s.text))); }
}

fn signing_command(found: &Path, provider: &str, account: &str, dir: &str, out: bool, remote: bool) -> Result<std::process::Command> {
    let (shown, args) = program::line(found, &provider::signing_for(provider, out, dir, remote))?;
    let mut cmd = std::process::Command::new(shown);
    cmd.args(args).current_dir(home::user()?);
    provider::as_sign_in(&mut cmd, provider, account)?;
    Ok(cmd)
}

/// Runs the provider's own sign-in or sign-out. Answers with its exit code, and whether what was
/// printed needs reading: it failed, or the sign-in is not the one the account is named for.
fn sign(provider: &str, account: &str, out: bool, remote_override: Option<bool>) -> Result<(u8, bool)> {
    if !account.is_empty() {
        ensure!(!home::account(account, provider)?.hidden, "Restore this account first with  entomatica account restore {account} --provider {provider}");
    }
    let (dir, found) = (limits::of(provider, account)?, provider::located(provider)?);
    let remote = !out && remote_override.unwrap_or_else(provider::is_remote_login);
    let mut cmd = signing_command(&found, provider, account, &dir, out, remote)?;
    let who = if account.is_empty() { format!("{provider}'s own sign-in") } else { format!("{account} ({provider})") };
    if remote {
        let mode = match provider {
            "codex" | "grok" => " (remote/SSH: device code)",
            "antigravity" => " (remote/SSH: no browser)",
            _ => " (remote/SSH)",
        };
        println!("Signing in to {who} with {}{mode}", found.display());
        match provider {
            "codex" | "grok" => println!("Open the link in your local browser and enter the one-time code shown below."),
            "antigravity" => println!("Open the link in your local browser, then paste the authorization code back into this terminal."),
            _ => println!("Open the link in your local browser and paste the authorization code back into this terminal if prompted."),
        }
    } else {
        println!("{} {who} with {}", if out { "Signing out" } else { "Signing in to" }, found.display());
    }
    io::stdout().flush()?;
    let ended = cmd.status().with_context(|| format!("Could not start {}", found.display()))?;
    if !ended.success() {
        println!("Its program ended with an error.");
        if remote && provider == "codex" {
            let acct_flag = if account.is_empty() { String::new() } else { format!(" --account {account}") };
            println!("If device-code sign-in is disabled for your Codex account, enable it in ChatGPT security settings, or forward port 1455 over SSH and run:  entomatica account login --provider codex{acct_flag} --browser");
        }
    } else {
        // A failed status check after changing logins must not identify the previous user.
        let _sync = usage::sync_lock(provider, &dir)?;
        usage::forget(provider, &dir);
    }
    let accounts = home::accounts()?;
    usage::sync(Some(provider), Some(account), 0)?;
    let mut read = !ended.success();
    for row in usage::rows_for(&accounts).as_array().into_iter().flatten().filter(|row| row["provider"] == provider && row["dir"] == dir.as_str()) {
        print_sign_in(row, &accounts);
        read |= row["signed_in"].as_bool() != Some(!out) || !jstr(row, "error").is_empty();
        if out || !ended.success() || row["signed_in"] != true { continue; }
        let email = jstr(row, "email");
        if account.contains('@') && !email.is_empty() && !email.eq_ignore_ascii_case(account) {
            read = true;
            println!("\nThis is not the account it is named for: {account} is now signed in as {}.\nTo change that, sign in again and choose {account} in the browser.", view::clean(email));
        }
    }
    Ok((u8::from(!ended.success()), read))
}

fn check_sign_in_idle(p: &str, name: &str, dir: &str) -> Result<()> {
    for (board, project) in home::list_trusted_boards()? {
        if !project.join(".entomatica/board.sqlite3").try_exists()? { continue; }
        let active = Board::open_readonly(&project).and_then(|db| {
            if db.pref("board")?.as_ref() != Some(&board) { return Ok(None); }
            db.active_sign_in(p, name, dir)
        }).with_context(|| format!("Could not check {} for running tasks. Use --hide to remove the account from the list only", board_name(&project)))?;
        if let Some(id) = active {
            bail!("#{id} of {} is running on {name}. Stop it first or use --hide to keep the session running", board_name(&project));
        }
    }
    Ok(())
}

/// Removing a discovered sign-in from the list never requires a provider or an active connection.
/// Only an explicit --logout may sign someone out while archiving a managed folder.
fn remove_sign_in(name: &str, p: &str, hide: bool, logout: bool) -> Result<()> {
    let acct = home::account(name, p)?;
    let managed = home::sign_in_made(&acct)?;
    ensure!(!logout || (managed && !acct.hidden), "Only a listed folder Entomatica made can be signed out and archived");
    if !acct.found && !hide {
        ensure!(home::account_forget(name, p)?, "The account changed. Refresh Accounts and try again");
        println!("Forgot {name}. Its folder and sign-in were left alone.");
        return Ok(());
    }
    if hide || acct.hidden || !managed {
        home::sign_in_hide(&acct)?;
        println!("Took {name} off the list. Its login and conversations are unchanged. To list it again, run  entomatica account restore {name} --provider {p}");
        return Ok(());
    }
    let dir = home::spelled(&acct.dir);
    ensure!(limits::here(p) != dir, "{name} is the current default sign-in. Use --hide to take its name off the list without moving its folder");
    let _sync = usage::sync_lock(p, &dir)?;
    check_sign_in_idle(p, name, &dir)?;
    if logout {
        let mut cmd = signing_command(&provider::located(p)?, p, name, &dir, true, false)?;
        ensure!(home::account(name, p)? == acct && home::sign_in_made(&acct)?, "The account changed. Refresh Accounts and try again");
        println!("Signing out of {name} with {p} before archiving its folder.");
        let done = cmd.status()?;
        ensure!(done.success(), "Could not sign {name} out. Its folder was left in place. Use --hide to remove it from the list only");
        usage::forget(p, &dir);
        check_sign_in_idle(p, name, &dir)?;
    } else {
        ensure!(usage::signed_in(p, &dir) != Some(true), "{name} is signed in. Use --hide to take it off the list or --logout to sign out and archive its folder");
    }
    let to = home::sign_in_away(&acct, now_u64())?;
    if !logout { usage::forget(p, &dir); }
    limits::ended_dir(p, &dir);
    println!("Archived {name}. Its conversations are in {}", to.display());
    Ok(())
}

fn cmd_account(args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["provider", "dir", "account", "fresh"], &["json", "own", "up", "down", "pause", "remote", "browser", "hidden", "hide", "logout"])?;
    let req_p = || o.opt_enum("provider", &PROVIDERS, "provider", false)?.context("Name the provider with --provider");
    if (o.has("remote") || o.has("browser")) && !matches!(o.rest_strs()[..], ["login"]) {
        bail!("--remote and --browser go with  account login");
    }
    ensure!(!o.has("hidden") || matches!(o.rest_strs()[..], ["list"]), "--hidden goes with  account list");
    ensure!(!(o.has("hide") || o.has("logout")) || matches!(o.rest_strs()[..], ["remove", _]), "--hide and --logout go with  account remove");
    ensure!(!(o.has("hide") && o.has("logout")), "Choose --hide or --logout");
    match o.rest_strs()[..] {
        ["list"] if o.has("hidden") => {
            let hidden = home::hidden_accounts()?;
            emit(o.has("json"), &hidden, || {
                if hidden.is_empty() { return "No removed accounts are available to restore.".into(); }
                hidden.iter().map(|a| format!("entomatica account restore {} --provider {}", a.name, a.provider)).collect::<Vec<_>>().join("\n")
            })?;
        }
        ["list"] | [] | ["usage"] => {
            let accounts = home::accounts()?;
            if o.has("json") {
                println!("{}", if o.rest.first().is_some_and(|w| w == "usage") { usage::rows_for(&accounts) } else { limits::accounts_for(&accounts) });
                return Ok(0);
            }
            let rows = usage::rows_for(&accounts).as_array().cloned().unwrap_or_default();
            for row in &rows { print_sign_in(row, &accounts); }
            if rows.iter().any(|r| r["asked"].as_u64().unwrap_or(0) == 0) { println!("Ask who is signed in and how much is used with  entomatica account sync"); }
        }
        ["sync"] => {
            user_only("asks the providers' programs who is signed in and how much is used")?;
            let (only, fresh) = (o.opt_enum("provider", &PROVIDERS, "provider", false)?, o.opt_num::<u64>("fresh", "--fresh takes a number of seconds")?.unwrap_or(0));
            let went = usage::sync(only.as_deref(), o.get("account").as_deref(), fresh)?;
            let accounts = home::accounts()?;
            let rows = usage::rows_for(&accounts);
            if o.has("json") { println!("{rows}"); } else {
                for row in rows.as_array().into_iter().flatten() {
                    if went.iter().any(|(s, _, asked)| *asked && row["provider"] == s.provider.as_str() && row["dir"] == s.dir.as_str()) { print_sign_in(row, &accounts); }
                }
                let left = went.iter().filter(|(_, _, asked)| !*asked).count();
                if left > 0 { println!("{left} asked less than {fresh} seconds ago were left alone."); }
            }
            let asked: Vec<_> = went.iter().filter(|(_, _, asked)| *asked).collect();
            if !asked.is_empty() && asked.iter().all(|(_, r, _)| r.signed_in.is_none() && r.windows.is_empty()) { return Ok(1); }
        }
        ["limits"] => {
            let rows = limits::rows().as_array().cloned().unwrap_or_default();
            emit(o.has("json"), &rows, || {
                if rows.is_empty() { return "No sign-in is noted at a usage limit.".to_owned(); }
                let mut lines: Vec<String> = rows.iter().map(|r| {
                    let mut who: Vec<String> = r["accounts"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                    if r["default"] == true { who.push("its own sign-in here".to_owned()); }
                    if who.is_empty() { who.push(jstr(r, "dir").to_owned()); }
                    format!("{:<12} {:<24} {}: {} (task #{} of {})", jstr(r, "provider"), who.join(", "), ago(r["at"].as_u64().unwrap_or(0)), view::clean(jstr(r, "text")), r["task"].as_u64().unwrap_or(0), view::clean(jstr(r, "project")))
                }).collect();
                lines.push("A note goes when a turn on that sign-in next ends as usual, or with  entomatica account limits forget --provider P [--account NAME]".to_owned());
                lines.join("\n")
            })?;
        }
        ["limits", "forget"] => {
            user_only("forgets a noted usage limit")?;
            let (p, acc) = (req_p()?, o.get("account").unwrap_or_default());
            let who = if acc.is_empty() { format!("{p}'s own sign-in here") } else { format!("{acc} ({p})") };
            println!("{}", if limits::forget(&p, &acc)? { format!("Forgot the stop noted for {who}.") } else { format!("No stop was noted for {who}.") });
        }
        ["new" | "restore", name] => {
            user_only("adds a sign-in to the list")?;
            let p = req_p()?;
            let (acct, restored) = home::sign_in_new(name, &p, o.rest[0] == "restore")?;
            if !restored {
                let dir = home::spelled(&acct.dir);
                usage::forget(&p, &dir);
                limits::ended_dir(&p, &dir);
            }
            if o.has("json") {
                println!("{}", json!({ "provider": p, "name": acct.name, "restored": restored }));
            } else if restored {
                println!("Brought back {}. Its login and conversations are unchanged.", acct.name);
            } else {
                println!("Made {} for a new {p} sign-in, listed as {name}. Nobody is signed in there yet: sign in with  entomatica account login --provider {p} --account {name}", acct.dir);
            }
        }
        ["login" | "logout"] => {
            let out = o.rest[0] == "logout";
            ensure!(!(o.has("remote") && o.has("browser")), "Use --remote or --browser, not both");
            let remote_override = if o.has("remote") { Some(true) } else if o.has("browser") { Some(false) } else { None };
            user_only(if out { "signs a provider out" } else { "signs in to a provider" })?;
            let outcome = req_p().and_then(|p| sign(&p, &o.get("account").unwrap_or_default(), out, remote_override));
            let read = !matches!(outcome, Ok((_, false)));
            return paused(o.has("pause") && read, outcome.map(|(code, _)| code));
        }
        ["move"] => {
            user_only("puts the sign-ins in order")?;
            let (p, acc) = (req_p()?, o.get("account"));
            ensure!(o.has("up") != o.has("down"), "Say which way with --up or --down");
            ensure!(o.has("own") != acc.is_some(), "Say which sign-in with --account NAME or --own");
            let dir = limits::of(&p, &acc.unwrap_or_default())?;
            let mut dirs: Vec<String> = usage::sign_ins().into_iter().filter(|s| s.provider == p).map(|s| s.dir).collect();
            ensure!(dirs.len() > 1, "{p} has one sign-in here, so there is no order to change");
            let at = dirs.iter().position(|d| *d == dir).context("That sign-in is not listed")?;
            match if o.has("up") { at.checked_sub(1) } else { Some(at + 1).filter(|&i| i < dirs.len()) } {
                Some(to) => { dirs.swap(at, to); home::set_order(&p, &dirs)?; }
                None => println!("It is already {}.", if o.has("up") { "first" } else { "last" }),
            }
            let names: Vec<String> = usage::rows().as_array().into_iter().flatten().filter(|r| r["provider"] == p)
                .map(|r| r["accounts"].as_array().and_then(|a| a.iter().find_map(Value::as_str)).unwrap_or("its own sign-in").to_owned()).collect();
            println!("{p}'s sign-ins, in order: {}", names.join(", "));
        }
        ["add", name] => { user_only("names a sign-in")?; home::account_add(home::Account { name: name.to_owned(), provider: req_p()?, dir: o.get("dir").unwrap_or_default(), found: false, hidden: false })?; println!("Named {name}. Sign in with the provider's own program if this folder is new."); }
        ["remove", name] => {
            user_only("removes a sign-in")?;
            let outcome = req_p().and_then(|p| remove_sign_in(name, &p, o.has("hide"), o.has("logout")));
            return paused(o.has("pause"), outcome.map(|()| 0));
        }
        _ => bail!("Use account list [--hidden], account usage [--json], account sync [--provider P [--account NAME]] [--fresh SECONDS], account new|restore NAME --provider P, account login --provider P [--account NAME] [--remote|--browser], account logout --provider P [--account NAME], account move --provider P (--account NAME | --own) (--up | --down), account add NAME --provider P [--dir FOLDER], account remove NAME --provider P [--hide|--logout], account limits [--json] or account limits forget --provider P [--account NAME]"),
    }
    Ok(0)
}

fn cmd_models(args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["provider", "account"], &["json"])?;
    let only = o.opt_enum("provider", &PROVIDERS, "provider", false)?;
    match o.rest_strs()[..] {
        [] => {
            ensure!(o.get("account").is_none(), "--account goes with  models sync");
            let report = models::report(only.as_deref())?;
            emit(o.has("json"), &report, || {
                let mut out = Vec::new();
                for row in report["providers"].as_array().into_iter().flatten() {
                    let (p, choices) = (jstr(row, "provider"), row["choices"].as_array().cloned().unwrap_or_default());
                    if choices.is_empty() { out.push(format!("{p}: not asked yet. Ask with  entomatica models sync --provider {p}")); continue; }
                    let who = match jstr(row, "account") { "" => String::new(), a => format!(", as {a}") };
                    out.push(format!("{p}: asked {}{who}", ago(row["at"].as_u64().unwrap_or(0))));
                    for c in choices {
                        let (val, id, lbl) = (jstr(&c, "value"), jstr(&c, "id"), jstr(&c, "label"));
                        let eff: Vec<&str> = c["efforts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        out.push(format!("  {val:<28} {lbl}{}{}{}{}",
                            if val == id { String::new() } else { format!("  runs {id}") },
                            if eff.is_empty() { String::new() } else { format!("  effort: {}", eff.join(", ")) },
                            if c["default"] == true { "  (the provider's default)" } else { "" },
                            if c["hidden"] == true { "  (hidden by the provider)" } else { "" }));
                    }
                }
                out.join("\n")
            })?;
        }
        ["sync"] => {
            user_only("asks a provider's program for its models")?;
            let acc = o.get("account").unwrap_or_default();
            ensure!(acc.is_empty() || only.is_some(), "Name the provider the account is for with --provider");
            let asked: Vec<&str> = match &only { Some(p) => vec![p.as_str()], None => PROVIDERS.to_vec() };
            let mut failed = 0;
            for (p, went) in models::sync(&asked, &acc, now_i64())? {
                match went { Ok(n) => println!("{p}: {n} models listed"), Err(why) => { failed += 1; println!("{p}: not asked: {why}. The list kept from before is unchanged"); } }
            }
            return Ok(u8::from(failed == asked.len()));
        }
        _ => bail!("Use models [--provider P] [--json] or models sync [--provider P] [--account A]"),
    }
    Ok(0)
}

fn look_allowed(ps: &[&str]) -> Result<()> { if ps.is_empty() { Ok(()) } else { user_only(&format!("sets {}", ps.join(", "))) } }
fn look_change(values: Vec<(&parts::Part, Option<Value>)>) -> Result<()> {
    look_allowed(&values.iter().filter(|(p, _)| p.person).map(|(p, _)| p.id.as_str()).collect::<Vec<_>>())?;
    home::look_change(|look| values.into_iter().try_for_each(|(p, v)| parts::set(look, &p.id, v)))
}
fn look_parts(verb: &str, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &[], if verb == "parts" { &["json"] } else { &[] })?;
    match (verb, &o.rest[..]) {
        ("parts", []) => { let look = home::look()?; if o.has("json") { println!("{}", parts::parts_json(&look)); } else { print!("{}", parts::parts_text(&look)); } }
        ("get", [id]) => println!("{}", parts::part(id)?.say(&parts::get(&home::look()?, id)?)),
        ("set", pairs) if !pairs.is_empty() && pairs.len() % 2 == 0 => {
            let values: Vec<_> = pairs.chunks(2).map(|pair| -> Result<_> { let p = parts::part(&pair[0])?; Ok((p, p.read(&pair[1])?)) }).collect::<Result<_>>()?;
            look_change(values.iter().map(|(p, v)| (*p, Some(v.clone()))).collect())?;
            for (p, v) in values { println!("{}: {}", p.id, p.say(&v)); }
        }
        ("unset", ids) if !ids.is_empty() => {
            let all: Vec<_> = ids.iter().map(|id| parts::part(id)).collect::<Result<_>>()?;
            look_change(all.iter().map(|p| (*p, None)).collect())?;
            let look = home::look()?;
            for p in all { println!("{}: {}", p.id, p.say(&parts::get(&look, &p.id)?)); }
        }
        _ => bail!("Use look parts [--json], look get ID, look set ID VALUE [ID VALUE ...], or look unset ID ..."),
    }
    Ok(())
}
fn cmd_look(args: &[OsString]) -> Result<()> {
    if let Some(verb) = args.first().and_then(|a| a.to_str()).filter(|a| ["parts", "get", "set", "unset"].contains(a)) { return look_parts(verb, &args[1..]); }
    let o = Opts::parse(args, &["set-file"], &["reset"])?;
    ensure!(o.rest.is_empty(), "Use look [--set-file F | --reset], or look parts, get, set or unset");
    match (o.get("set-file"), o.has("reset")) {
        (Some(_), true) => bail!("Use --set-file or --reset, not both"),
        (Some(f), false) => { check_session_file_read(&f, "--set-file")?; home::look_set(Path::new(&f), look_allowed)?; println!("Saved the look. Every board and client shares it."); }
        (None, true) => {
            look_allowed(&parts::check(&json!({}), &home::look().unwrap_or_default())?)?;
            println!("{}", if home::look_reset()? { "Removed the look. Clients go back to their own defaults." } else { "No look was stored." });
        }
        (None, false) => println!("{}", home::look()?),
    }
    Ok(())
}

fn cmd_pref(db: &Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &["value", "value-file"], &["clear"])?;
    ensure!(o.rest.len() <= 1, "Use pref [KEY [--value V | --value-file F | --clear]]");
    let value = o.text("value")?;
    let Some(key) = o.rest.first() else {
        ensure!(value.is_none() && !o.has("clear"), "Name the preference, as in  pref ui.card-size --value roomy");
        println!("{}", Value::Object(db.prefs("ui.")?.into_iter().map(|(k, v)| (k, Value::String(v))).collect()));
        return Ok(());
    };
    ensure!(key.starts_with("ui.") && (4..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)),
        "A preference's name starts with ui. and has 4 to 64 of a-z 0-9 . _ -");
    match (value, o.has("clear")) {
        (Some(_), true) => bail!("Use --value or --clear, not both"),
        (Some(v), false) => { if POLICY_PREFS.contains(&key.as_str()) { user_only("changes a board policy preference")?; } ensure!(v.len() <= 64 << 10, "A preference can be at most 64 KiB"); db.set_pref(key, &v)?; println!("Saved {key}"); }
        (None, true) => { if POLICY_PREFS.contains(&key.as_str()) { user_only("changes a board policy preference")?; } db.clear_pref(key)?; println!("Cleared {key}"); }
        (None, false) => println!("{}", db.pref(key)?.context("No such preference")?),
    }
    Ok(())
}

fn fence_deny_json(why: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!("[entomatica] {why}"),
        }
    })
}

fn cmd_fence(args: &[OsString], named: Option<PathBuf>) -> Result<u8> {
    let deny = |why: &str| -> Result<u8> {
        println!("{}", fence_deny_json(why));
        Ok(2)
    };
    let (Ok(o), Ok(proj)) = (Opts::parse(args, &["task"], &["no-worktree"]), project(named, false)) else {
        return deny("Invalid fence arguments or project path; blocking command (fail-closed).");
    };
    let mut raw = Vec::new();
    if io::stdin().lock().take((FENCE_MAX_BYTES + 1) as u64).read_to_end(&mut raw).is_err() {
        return deny("Could not read PreToolUse hook payload; blocking command (fail-closed).");
    }
    if raw.len() > FENCE_MAX_BYTES {
        return deny("PreToolUse hook payload exceeded 1 MiB limit; blocking command (fail-closed).");
    }
    let Ok(event) = serde_json::from_slice::<Value>(&raw) else {
        return deny("Malformed PreToolUse hook JSON; blocking command (fail-closed).");
    };
    let guard = env::var(fence::GUARD_ENV).ok().as_deref() == Some("1");
    if let Some(refusal) = fence::answer_with(&event, (!o.has("no-worktree")).then_some(proj.as_path()), guard) {
        println!("{refusal}");
        let why = refusal["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
        let task = o.get("task").and_then(|n| n.parse::<u32>().ok()).or_else(|| own_checked().ok().flatten());
        if let (Some(task), Ok(db)) = (task, Board::open(&proj)) {
            let _ = db.record(task, "fence", &json!({ "refused": handoff::redact(event["tool_input"]["command"].as_str().unwrap_or_default()), "why": why }).to_string());
        }
    }
    Ok(0)
}

fn fast_git_head_facts(dir: &Path) -> Option<Vec<(String, String)>> {
    let dot = dir.join(".git");
    let git_dir = if dot.is_dir() { dot } else {
        let raw = fs::read_to_string(&dot).ok()?;
        let p = PathBuf::from(raw.lines().next()?.trim().strip_prefix("gitdir:")?.trim());
        if p.is_absolute() { p } else { dir.join(p) }
    };
    let head_raw = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head_raw.trim();
    if let Some(ref_path) = head.strip_prefix("ref:").map(str::trim) {
        let branch = ref_path.strip_prefix("refs/heads/").unwrap_or(ref_path);
        let common = fs::read_to_string(git_dir.join("commondir")).ok().map(|c| { let p = PathBuf::from(c.trim()); if p.is_absolute() { p } else { git_dir.join(p) } }).unwrap_or_else(|| git_dir.clone());
        let sha_raw = fs::read_to_string(git_dir.join(ref_path)).or_else(|_| fs::read_to_string(common.join(ref_path))).ok()?;
        let sha = sha_raw.trim();
        (sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| vec![("branch".to_owned(), branch.to_owned()), ("head".to_owned(), sha[..7].to_owned())])
    } else {
        (head.len() >= 7 && head.bytes().all(|b| b.is_ascii_hexdigit())).then(|| vec![("head".to_owned(), head[..7].to_owned())])
    }
}

fn cmd_hook(args: &[OsString], named: Option<PathBuf>) -> Result<()> {
    if let Some(sub) = args.first().and_then(|s| s.to_str()).filter(|s| matches!(*s, "subagent-brief" | "receipt-gate")) {
        if let Ok(out) = (|| -> Result<String> {
            let (proj, stdin) = (project(named.clone(), false)?, read_stdin_capped(4 << 20)?);
            let (roles, gd) = (subagent_hooks::load_roles(&proj)?, subagent_git_dir(&proj, &stdin));
            let facts = fast_git_head_facts(&gd).unwrap_or_else(|| {
                let mut out = Vec::new();
                if let Ok(raw) = session::read_git(&gd, &["rev-parse", "--abbrev-ref", "HEAD", "--short", "HEAD"]) {
                    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
                    if let Some(b) = lines.next().filter(|&b| b != "HEAD") { out.push(("branch".to_owned(), b.to_owned())); }
                    if let Some(h) = lines.next() { out.push(("head".to_owned(), h.to_owned())); }
                }
                out
            });
            Ok(subagent_hooks::run_hook(sub, &stdin, &roles, &facts))
        })() { if !out.is_empty() { println!("{out}"); } }
        return Ok(());
    }
    let _ = (|| -> Result<()> {
        let o = Opts::parse(args, &["task", "attempt"], &[])?;
        let mut db = Board::open(&project(named, false)?)?;
        hooks::run(&mut db, o.one("hook PROVIDER")?, o.get("task").and_then(|n| n.parse().ok()), o.get("attempt").and_then(|n| n.parse().ok()))
    })();
    Ok(())
}

fn cmd_import(proj: &Path, args: &[OsString]) -> Result<()> {
    ensure!(own_checked()?.is_none(), "Only the user can import tasks from Entomatical");
    let o = Opts::parse_empty(args, &["limit"], &["dry-run", "open-only", "no-worktrees", "allow-bypass", "json"], "import-entomatical [--dry-run] [--open-only] [--no-worktrees] [--allow-bypass] [--limit N] [--json]")?;
    let r = import_entomatical::run(proj, import_entomatical::Options { dry_run: o.has("dry-run"), open_only: o.has("open-only"), adopt_worktrees: !o.has("no-worktrees"), allow_bypass: o.has("allow-bypass"), limit: o.opt_u32("limit")?.unwrap_or(4) })?;
    emit(o.has("json"), &r, || {
        let mut lines = vec![format!("{} {} of {} Entomatical cards ({} open, {} done; {} already imported, {} running skipped).", if r.dry_run { "Would import" } else { "Imported" }, r.imported, r.total, r.imported_open, r.imported_done, r.skipped_existing, r.skipped_running)];
        if !r.dry_run && (r.turns_imported > 0 || r.worktrees_adopted > 0) { lines.push(format!("Preserved {} turn(s), adopted {} branch(es), copied {} uncommitted file(s).", r.turns_imported, r.worktrees_adopted, r.dirty_files_copied)); }
        if !r.dry_run && r.imported > 0 { lines.push("Imported boards are not trusted automatically. Inspect imported tasks, then run  entomatica trust".to_owned()); }
        for w in &r.warnings { eprintln!("Warning: {w}"); }
        lines.join("\n")
    })
}

fn cmd_add(db: &mut Board, args: &[OsString]) -> Result<u8> {
    let mut valued = FIELDS.to_vec();
    valued.extend(["handoff", "check-preset"]);
    let o = Opts::parse(args, &valued, &["worktree", "start", "no-checks", "untitled", "plan-first", "allow-unlisted", "goal", "swarm"])?;
    if o.has("allow-unlisted") { user_only("allows an unlisted model on a task")?; }
    let (mut fields, caller) = (o.fields_checked(db, None)?, own_checked()?);
    (fields.source, fields.opener) = (Some(caller_source(caller)), caller);
    if let Some(me) = caller { inherit_sign_in(db, me, &mut fields)?; let _ = db.maybe_auto_delegate(me)?; if fields.parent.is_none() && db.under_grant(me)?.is_some() { fields.parent = Some(me); } }
    let from = match o.get("handoff") {
        Some(name) => {
            ensure!(fields.prompt.is_none(), "Use --prompt or --handoff, not both");
            let doc = handoff::named(&db.project, &name)?;
            fields.prompt = Some(handoff::prompt_of(&doc.file, &fs::read_to_string(&doc.file).with_context(|| format!("Cannot read {}", doc.file.display()))?).0);
            Some(doc.title)
        }
        None => None,
    };
    ensure!(o.rest.len() <= 1, "Use add [OPTIONS] [TITLE]");
    let (named, given) = (!o.rest.is_empty() && !o.has("untitled"), o.rest.first().cloned().or(from));
    ensure!(given.is_some() || fields.prompt.as_deref().is_some_and(|p| !p.trim().is_empty()), "Use add [OPTIONS] [TITLE], with a title or a prompt");
    let title = given.clone().unwrap_or_else(|| crate::board::prompt_title(fields.prompt.as_deref().unwrap_or_default()));
    if o.has("plan-first") {
        let guide = plans::plan_first_instructions(&title, &plans::plans_dir(&db.project));
        fields.prompt = Some(match fields.prompt.take() { Some(p) if !p.trim().is_empty() => format!("{guide}\n\n{p}"), _ => guide });
        if fields.permission.is_none() { fields.permission = Some("plan".to_owned()); }
    }
    let alike = alike::overlap(&title, fields.prompt.as_deref().unwrap_or_default(), &db.open_tasks_for_overlap()?, fields.parent);
    let id = db.add(given.as_deref(), named, o.has("worktree"), &fields)?;
    if o.has("allow-unlisted") { db.set_fact(id, "allow_unlisted", "1")?; }
    horizon::observe_queued_warn(db, id);
    println!("{}", if o.has("worktree") { format!("Queued #{id} in an isolated worktree") } else { format!("Queued #{id}") });
    let added = db.task(id)?;
    if let Some(h) = added.delegated_under { if let Some(g) = db.grant(h)? {
        println!("#{id} is below #{} and counts against #{h}'s delegation: {} of {} open, {} of {} opened in all. Its permission is {}",
            added.parent.unwrap_or(h), g["used"]["open"], g["open"], g["used"]["total"], g["total"],
            if added.permission.is_empty() { "the provider's own default" } else { added.permission.as_str() });
    } }
    for hit in alike { eprintln!("Note: #{id} looks like #{} \"{}\" ({}): both name {}.", hit.id, hit.title, hit.state, hit.reasons.join("; ")); }
    point_out_task(&added);
    if o.has("start") {
        check_launch_guards(db, &added, false)?;
        if let Some(me) = caller {
            db.delegator(me, id)?;
            return delegated_start_task(db, me, &added);
        }
        let res = begin_task(db, &added, added.place != "terminal", None, None);
        return started(db, Some(id), res);
    }
    Ok(0)
}

fn cmd_edit(db: &mut Board, args: &[OsString]) -> Result<()> {
    let mut valued = FIELDS.to_vec();
    valued.extend(["title", "deliver", "check-preset"]);
    let (o, id) = Opts::parse_id(args, &valued, &["no-checks", "allow-unlisted", "goal", "no-goal", "swarm", "no-swarm", "no-agy-orchestrator"], "edit ID [OPTIONS]")?;
    if let Some(me) = own_checked()? {
        db.delegator(me, id)?;
        db.acting(me, id, "changes a task")?;
        let only = "Under delegation a session changes only a task's prompt, model, effort and permission. Nothing was changed";
        ensure!(!o.given("title") && !o.given("deliver") && !o.has("no-checks") && o.all("check-preset").is_empty() && !o.has("allow-unlisted") && !o.given("ultracode"), "{only}");
        let f = o.fields_checked(db, None)?;
        ensure!(f.provider.is_none() && f.account.is_none() && f.place.is_none() && f.parent.is_none() && f.after.is_none() && f.checks.is_none() && f.ultracode.is_none() && f.goal_mode.is_none() && f.swarm_mode.is_none() && f.agy_orchestrator.is_none(), "{only}");
        let task = db.task(id)?;
        ensure!(task.state == "queued" && task.attempt == 0, "Task #{id} has started. Under delegation only a task that has not started is changed. Nothing was changed");
        if let (Some(asked), Some(parent)) = (&f.permission, task.parent) {
            let theirs = db.task(parent)?.permission;
            ensure!(!delegation::widens(asked, &theirs),
                "A task under delegation keeps a permission no wider than its parent's, and #{parent} has {}. Nothing was changed",
                if theirs.is_empty() { "the provider's own default" } else { theirs.as_str() });
        }
        let what: Vec<&str> = [(f.prompt.is_some(), "prompt"), (f.model.is_some(), "model"), (f.effort.is_some(), "effort"), (f.permission.is_some(), "permission")]
            .into_iter().filter(|(g, _)| *g).map(|(_, n)| n).collect();
        ensure!(!what.is_empty(), "Name what to change: --prompt, --prompt-file, --model, --effort or --permission");
        db.edit(id, None, &f)?;
        println!("#{id} changed");
        return db.acted(me, id, &format!("Changed #{id}'s {}", what.join(", ")), &format!("Its {} changed by #{me} under its delegation", what.join(", ")));
    }
    let deliver = if o.given("deliver") {
        user_only("sets when a task's work is brought into the project's branch")?;
        o.opt_num::<u32>("deliver", "Use --deliver N, a number of turns, or 0 for never")?
    } else { None };
    if o.has("allow-unlisted") { user_only("allows an unlisted model on a task")?; }
    let f = o.fields_checked(db, Some(id))?;
    let changed = f.prompt.is_some() || f.provider.is_some() || f.model.is_some() || f.effort.is_some() || f.account.is_some()
        || f.permission.is_some() || f.ultracode.is_some() || f.place.is_some() || f.parent.is_some() || f.after.is_some()
        || f.checks.is_some() || f.goal_mode.is_some() || f.swarm_mode.is_some() || f.agy_orchestrator.is_some();
    let cancelled = db.at_once(|db| {
        let cancelled = if o.given("title") || changed || (deliver.is_none() && !o.has("allow-unlisted")) { db.edit(id, o.get("title").as_deref(), &f)? } else { false };
        if let Some(turns) = deliver { db.set_deliver(id, turns)?; }
        if o.has("allow-unlisted") { db.set_fact(id, "allow_unlisted", "1")?; }
        Ok(cancelled)
    })?;
    println!("#{id} changed");
    if cancelled { println!("Its start scheduled after a reset was cancelled: that reset was its old sign-in's. Schedule it again with  entomatica schedule {id} --after-reset"); }
    if f.account.is_some() || f.provider.is_some() { point_out_task(&db.task(id)?); }
    Ok(())
}

fn cmd_deliver(db: &mut Board, args: &[OsString]) -> Result<u8> {
    let o = Opts::parse(args, &["every", "target"], &["due", "anyway", "all"])?;
    if o.given("every") || o.given("target") {
        user_only("sets how often and where tasks auto-commit and sync worktrees")?;
        ensure!(o.rest.is_empty() && !o.has("due") && !o.has("anyway"), "Use deliver [--every N [--all]] [--target local|remote|both]");
        if o.given("every") {
            let t = o.opt_num::<u32>("every", "Use deliver --every N, a number of turns, or 0 for never")?.unwrap_or(0);
            if o.has("all") {
                db.set_every_all(t)?;
                println!("{}", if t == 0 { "Auto-sync is off for all open and future worktree tasks.".to_owned() }
                    else { format!("All open and future worktree tasks auto-sync every {t} turns, and when their session ends.") });
            } else {
                db.set_every(t)?;
                println!("{}", if t == 0 { "Worktree tasks added from now on are not delivered by themselves. Tasks already on the board keep their own setting.".to_owned() }
                    else { format!("A worktree task added from now on brings its work in every {t} turns, and when its session ends. Tasks already on the board are not changed: opt one in with  entomatica edit ID --deliver {t}") });
            }
        }
        if let Some(target) = o.get("target") {
            let target = target.trim().to_ascii_lowercase();
            db.set_deliver_target(&target)?;
            println!("{}", match target.as_str() {
                "remote" => "Worktree auto-sync pushes each task's branch to the remote without touching local main.",
                "both" => "Worktree auto-sync merges into local main and pushes to the remote.",
                _ => "Worktree auto-sync merges into local main only and pushes nothing.",
            });
        }
        return Ok(0);
    }
    user_only("brings a task's work into the project's branch")?;
    let id = target(o.one("deliver ID [--due | --anyway]")?)?;
    o.exclusive("due", "anyway", "Use --due or --anyway, not both")?;
    deliver::deliver(db, id, if o.has("due") { Asked::Due } else if o.has("anyway") { Asked::Anyway } else { Asked::Now })
}

fn cmd_show(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (o, id) = Opts::parse_id(args, &[], &["json"], "show ID [--json]")?;
    let mut task = db.task(id)?;
    history::fill(db, std::slice::from_mut(&mut task))?;
    let (recent, (mut more, facts)) = (db.recent_events(id, 15)?, db.detail_with_facts(id, true)?);
    more["delegation_log"] = db.delegation_log(id)?;
    if task.place == "panel" {
        match task.provider.as_str() {
            "antigravity" => { more["panel_mode"] = json!(panel::MODE); }
            "codex" => { more["runs_in"] = json!(codex_panel::RUNS_IN); more["panel_mode"] = json!(codex_panel::mode(&task.permission)); }
            "grok" => { more["runs_in"] = json!(grok_panel::RUNS_IN); more["panel_mode"] = json!(grok_panel::MODE); }
            _ => {}
        }
    }
    if let Some(v) = facts.get("codex.goal").and_then(|t| serde_json::from_str::<Value>(t).ok()) { more["goal"] = v; }
    let (window, older) = db.activity_window(id, STRIP_WIDTH, STRIP_BUCKETS as i64)?;
    let pts: Vec<_> = window.iter().map(|&(at, error)| activity::EventPoint { at, error }).collect();
    let mut strip = activity::activity_strip(&pts, STRIP_WIDTH, STRIP_BUCKETS);
    while older && !strip.is_empty() && strip.len() < STRIP_BUCKETS {
        let end = strip[0].start;
        strip.insert(0, activity::ActivityBucket { start: end - STRIP_WIDTH, end, count: 0, errors: 0, intensity: 0 });
    }
    if !strip.is_empty() { more["activity_strip"] = serde_json::to_value(&strip)?; }
    let children = db.children(id)?;
    let lanes = activity::child_lanes(&children.iter().map(|t| activity::ChildTask { id: t.id, parent: t.parent, title: &t.title, state: &t.state, group: t.group, line: &t.line }).collect::<Vec<_>>(), id);
    if !lanes.is_empty() { more["child_lanes"] = serde_json::to_value(&lanes)?; }
    if task.provider == "antigravity" && !task.session.is_empty() {
        let stores = crate::agy_swarm::stores();
        if let Some(sw) = crate::agy_swarm::load_detail_in(&stores, &task.session, 30) {
            more["swarm"] = serde_json::to_value(&sw)?;
        }
    }
    if home::trusted(db).unwrap_or(false) {
        if let Some((kind, path)) = session::transcript(db, id).and_then(|(k, p)| Some((k, safe_transcript_path(&p)?))) {
            if let Ok((cursor, moved)) = transcripts::TranscriptCursor::resume(facts.get(session::TRANSCRIPT_READER).map(String::as_str), &path, kind) {
                if moved { let _ = db.set_fact(id, session::TRANSCRIPT_READER, &serde_json::to_string(&cursor)?); }
                cursor.fill_card(&mut more);
                let live = matches!(task.state.as_str(), "starting" | "running" | "interrupted")
                    || task.group == "running"
                    || task.swarm.as_ref().is_some_and(crate::agy_swarm::is_active);
                more["subagents"] = Value::Array(agents::list(db, id, live));
            }
        }
        if task.state == "running" {
            if let Some(p) = facts.get("transcript.path").and_then(|tp| safe_transcript_path(Path::new(tp.trim()))).and_then(|safe| activity::partial_reply(&safe, 400)) { more["partial_reply"] = json!(p); }
        }
    }
    if !matches!(task.state.as_str(), "starting" | "running" | "done") {
        if let Some(s) = limits::standing(&task.provider, &task.account) { more["sign_in_limit"] = json!({ "text": s.text, "at": s.at, "task": s.task, "project": s.project }); }
    }
    if o.has("json") { println!("{}", json!({ "task": task, "events": recent, "detail": more })); Ok(()) } else { view::detail(&task, &recent, &more) }
}

fn cmd_search(db: &Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &["n", "files"], &["json", "docs", "done", "no-deleted"])?;
    ensure!(!o.rest.is_empty(), "Use search WORDS [--n N] [--done] [--files A,B] [--no-deleted] [--json [--docs]]");
    let most = o.opt_u32("n")?.unwrap_or(20).min(200);
    if o.has("done") {
        let backend = search_index::ensure_schema(db.conn())?;
        if let Err(e) = search_index::sync_from_board_tables(db.conn(), now_i64(), backend) { eprintln!("Search index sync warning: {e:#}"); }
        let hits = search_index::search(db.conn(), &o.rest.join(" "), &search_index::SearchOptions {
            limit: most as usize, files: o.opt_csv("files").unwrap_or_default(), include_deleted: !o.has("no-deleted"), ..search_index::SearchOptions::default()
        }, backend)?;
        return emit(o.has("json"), &hits, || search_index::format_hits_text(&hits));
    }
    let (mut found, docs) = (db.search(&o.rest, most)?, handoff::search(&db.project, &o.rest));
    if o.has("json") { if o.has("docs") { found.extend(docs); } println!("{}", Value::Array(found)); }
    else if found.is_empty() && docs.is_empty() { println!("No task holds all of those words."); }
    else {
        for d in &docs { println!("{:>6}   {:<8} {}", "doc", jstr(d, "day"), jstr(d, "handoff")); if !jstr(d, "match").is_empty() { println!("{:>9}{}", "", jstr(d, "match")); } }
        for t in &found { println!("{:>6}   {:<8} {}", t["id"], jstr(t, "state"), jstr(t, "title")); let m = jstr(t, "match"); if !m.is_empty() && m != jstr(t, "title") { println!("{:>9}{m}", ""); } }
    }
    Ok(())
}

fn cmd_errors(db: &Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse_empty(args, &["n"], &["json", "clear"], "errors [--n N] [--json | --clear]")?;
    if o.has("clear") { user_only("clears the record of errors")?; println!("{}", if faults::clear(db)? { "Cleared the record of errors." } else { "There was no record of errors." }); return Ok(()); }
    let all = faults::read(db, o.opt_u32("n")?.unwrap_or(50) as usize)?;
    if o.has("json") { println!("{}", serde_json::to_string(&all)?); return Ok(()); }
    emit(false, &all, || {
        if all.is_empty() { return "Nothing has gone wrong that was recorded.".to_owned(); }
        all.iter().flat_map(|l| {
            let task = l["task"].as_u64().map(|id| format!("#{id} ")).unwrap_or_default();
            std::iter::once(format!("{:<11} {:<8} {task}{}", ago(l["at"].as_u64().unwrap_or(0)), jstr(l, "action"), jstr(l, "title")))
                .chain(jstr(l, "message").lines().map(|t| format!("    {t}")))
        }).collect::<Vec<_>>().join("\n")
    })
}

fn launch_task(db: &mut Board, word: &str, anyway: bool, detach: bool, tail: Option<Vec<OsString>>, force_terminal: bool, resume_prompt: Option<&str>) -> Result<u8> {
    let (id, caller) = (chosen(db, word)?, own_checked()?);
    let task = db.task(id)?;
    check_launch_guards(db, &task, anyway)?;
    if let Some(me) = caller { db.delegator(me, id)?; return delegated_start_task(db, me, &task); }
    let res = if force_terminal {
        planned_task(db, task, Shown::Terminal, None).and_then(|(p, a)| session::run(db, Some(id), Program::Planned(p, a)))
    } else {
        begin_task(db, &task, detach, tail, resume_prompt)
    };
    started(db, Some(id), res)
}

fn cmd_run(db: &mut Board, args: &[OsString]) -> Result<u8> {
    let o = Opts::parse_with_tail(args, &[], &["anyway"])?;
    let (word, anyway) = (o.one("run ID|next [--anyway] [-- PROGRAM ...]")?, o.has("anyway"));
    if let Some(tail) = &o.tail {
        user_only("runs an arbitrary program with -- PROGRAM")?;
        home::require(db)?;
        let id = (word != "next").then(|| number(word)).transpose()?;
        if let Some(tid) = id { let t = db.task(tid)?; check_launch_guards(db, &t, anyway)?; }
        let (prog, rest) = tail.split_first().context("Name the program after --")?;
        let run = session::run(db, id, Program::Given(prog, rest));
        return started(db, id, run);
    }
    launch_task(db, word, anyway, false, None, true, None)
}

fn cmd_start(db: &mut Board, args: &[OsString]) -> Result<u8> {
    let o = Opts::parse_with_tail(args, &["resume-prompt", "resume-prompt-file"], &["detach", "anyway"])?;
    ensure!(own_checked()?.is_none() || o.tail.is_none(), "Only the user can run an arbitrary program with -- PROGRAM. Leave out the program");
    let resume_prompt = o.text("resume-prompt")?.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if resume_prompt.is_some() {
        user_only("resumes a session with a prompt")?;
        ensure!(o.tail.is_none(), "Use --resume-prompt without -- PROGRAM");
    }
    let word = o.one("start ID|next [--detach] [--anyway] [--resume-prompt T|--resume-prompt-file F] [-- PROGRAM ...]")?.to_owned();
    launch_task(db, &word, o.has("anyway"), o.has("detach"), o.tail, false, resume_prompt.as_deref())
}

/// A task that a session opens goes on with the sign-in the session has, and its card says so. Its
/// program would get that sign-in from the environment anyway, but only when the session starts it:
/// resumed from the board it would look for its conversation in another sign-in's folder.
fn inherit_sign_in(db: &mut Board, me: u32, fields: &mut Fields) -> Result<()> {
    let Some(provider) = fields.provider.as_deref().map(str::trim).filter(|p| !p.is_empty() && fields.account.is_none()) else { return Ok(()) };
    let own = db.task(me)?;
    let account = Some(own.account).filter(|a| own.provider == provider && !a.is_empty()).or_else(|| home::account_here(provider));
    fields.account = account.filter(|a| crate::provider::one_sign_in(provider, fields.place.as_deref().unwrap_or_default(), a).is_ok());
    Ok(())
}

/// Asks a model of any provider, as a subtask the user sees, can open and can stop.
fn cmd_consult(db: &mut Board, args: &[OsString]) -> Result<u8> {
    let usage = "consult --provider P [--model M] [--effort E] [--account A] [--permission PERM] (--prompt-file F|--prompt T) [--timeout S] [--keep] [TITLE] | consult --again ID [--timeout S] [--keep]";
    let o = Opts::parse(args, &["provider", "model", "effort", "account", "permission", "prompt", "prompt-file", "timeout", "again"], &["keep"])?;
    let me = own_checked()?.context("consult is for a task's session. Add a task of your own with  entomatica add --start")?;
    let timeout = o.opt_parse::<u64>("timeout")?.unwrap_or(540);
    let id = if let Some(again) = o.get("again") {
        ensure!(o.rest.is_empty() && !o.given("provider"), "Use {usage}");
        let id = target(&again)?;
        db.delegator(me, id)?;
        id
    } else {
        ensure!(o.rest.len() <= 1, "Use {usage}");
        let mut fields = o.fields_checked(db, None)?;
        ensure!(fields.prompt.as_deref().is_some_and(|p| !p.trim().is_empty()), "Say what to ask with --prompt-file F or --prompt T");
        let provider = fields.provider.clone().filter(|p| !p.is_empty()).with_context(|| format!("Name the provider to ask with --provider. Use one of: {}", PROVIDERS.join(", ")))?;
        let _ = db.maybe_auto_delegate(me)?;
        ensure!(db.under_grant(me)?.is_some(), "The user's settings do not let this board's sessions open subtasks. Nothing was added");
        (fields.source, fields.opener, fields.parent, fields.place) = (Some(caller_source(Some(me))), Some(me), Some(me), Some("held".to_owned()));
        inherit_sign_in(db, me, &mut fields)?;
        let title = o.rest.first().cloned();
        let id = db.add(title.as_deref(), title.is_some(), false, &fields)?;
        horizon::observe_queued_warn(db, id);
        eprintln!("Asking {provider} as subtask #{id}. If this command is cut off, go on with  consult --again {id}");
        let task = db.task(id)?;
        check_launch_guards(db, &task, false)?;
        db.delegator(me, id)?;
        delegated_start_task(db, me, &task)?;
        id
    };
    let deadline = Instant::now() + Duration::from_secs(timeout.min(86_400));
    let (mut idle, mut looked, mut seen, mut checked_at) = (None::<Instant>, None::<Instant>, None::<i64>, Instant::now());
    let mut cached_task: Option<Task> = None;
    let (task, own) = loop {
        let ver = db.data_version().ok();
        let need_read = cached_task.is_none() || ver.is_none() || ver != seen || checked_at.elapsed() >= Duration::from_secs(2);
        if need_read {
            (seen, checked_at) = (ver, Instant::now());
            cached_task = Some(db.task(id)?);
        }
        let task = cached_task.as_ref().expect("task loaded");
        ensure!(task.state != "queued", "#{id} has not started. Start it with  start {id}");
        if task.attention == "asked" {
            println!("#{id} waits for an answer that only the user can give, on its card. Then go on with  consult --again {id}");
            return Ok(3);
        }
        if matches!(task.state.as_str(), "review" | "failed" | "done") { break (cached_task.take().unwrap(), None); }
        if task.attention == "idle" {
            // The word that a turn ended can come a moment before its answer.
            let since = *idle.get_or_insert_with(Instant::now);
            if (need_read && db.turns(id, 1)?.last().is_some_and(|t| t.replied.is_some())) || since.elapsed() > Duration::from_secs(10) {
                break (cached_task.take().unwrap(), None);
            }
        } else { idle = None; }
        // Grok tells the board nothing in a terminal, so the end of its turn is read from its record.
        if task.provider == "grok" && looked.is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
            looked = Some(Instant::now());
            if let Some((state, said)) = agents::answer(db, id).filter(|(s, said)| *s != agents::State::Running && !said.is_empty()) {
                break (cached_task.take().unwrap(), Some((state, said)));
            }
        }
        if Instant::now() >= deadline {
            println!("#{id} is still at work. Go on waiting with  consult --again {id}");
            return Ok(2);
        }
        thread::sleep(Duration::from_millis(500));
    };
    // The whole answer is in the session's own record; the board keeps the beginning of it.
    let kept = db.turns(id, 1)?.pop().map(|t| t.reply).unwrap_or_default();
    let said = own.or_else(|| agents::answer(db, id)).map(|(_, said)| said).filter(|s| s.len() >= kept.len()).unwrap_or(kept);
    if said.trim().is_empty() { println!("#{id} ended with no answer the board could read. See  show {id}"); return Ok(1); }
    println!("{}", said.trim_end());
    if o.has("keep") { return Ok(0); }
    if matches!(task.state.as_str(), "starting" | "running") {
        delegated_op(db, id, "stops a session", "Stopped", ": it had answered", |db| attach::stop(db, id))?;
        let until = Instant::now() + Duration::from_secs(15);
        while matches!(db.task(id)?.state.as_str(), "starting" | "running") && Instant::now() < until { thread::sleep(Duration::from_millis(200)); }
    }
    if matches!(db.task(id)?.state.as_str(), "review" | "failed") { db.change(id, "done")?; } else if db.task(id)?.state != "done" { eprintln!("#{id} has not stopped yet, so it is not marked done"); }
    Ok(0)
}

fn cmd_delegate(db: &mut Board, args: &[OsString]) -> Result<()> {
    user_only("lets a task delegate")?;
    let usage = "delegate ID [--open N] [--total N] [--depth N] [--running N] | delegate ID --off";
    let (o, id) = Opts::parse_id(args, &["open", "total", "depth", "running"], &["off"], usage)?;
    let given = delegation::Limits { open: o.opt_u32("open")?, total: o.opt_u32("total")?, depth: o.opt_u32("depth")?, running: o.opt_u32("running")? };
    let asked = given.open.is_some() || given.total.is_some() || given.depth.is_some() || given.running.is_some();
    if o.has("off") {
        ensure!(!asked, "Use {usage}");
        db.undelegate(id)?;
        if delegation::auto_delegate_enabled(db) { println!("#{id}'s own limits are gone. Its session may still run subtasks, as every task's may by default. To turn that off for this board:  entomatica pref ui.auto_delegate --value 0"); return Ok(()); }
        let note = db.note(id, None, &format!("The user took back task #{id}'s delegation. Stopping and closing other tasks are the user's again, and the tasks you add no longer count against a grant."))?;
        db.record(id, "note", &note.to_string())?;
        println!("#{id} may no longer delegate. The tasks opened under it stay as they are. Its session is refused its next stop or close, and starts and edits as any session without a grant does");
        return Ok(());
    }
    if !asked { if let Some(g) = db.grant(id)? { println!("#{id} may delegate: {}", limits_said(&g)); return Ok(()); } }
    let (new, _) = db.delegate(id, &given)?;
    let grant = db.grant(id)?.context("The grant was not kept")?;
    if new {
        println!("#{id} may now start, stop, edit and close the tasks its session opens, and those they open, and delete one that has never run: {}. Each thing it does is on both tasks' records. Take it back with  entomatica delegate {id} --off", limits_said(&grant));
        if let Some(text) = hooks::delegation_brief(db, id) {
            let note = db.note(id, None, &text)?;
            db.record(id, "note", &note.to_string())?;
            println!("Left for #{id}, whose session reads it with  entomatica receive. A session that starts from now on is told it at its start");
        }
    } else { println!("#{id}'s delegation now allows {}", limits_said(&grant)); }
    Ok(())
}

fn cmd_panel(db: &mut Board, args: &[OsString]) -> Result<u8> {
    user_only("opens a task in a provider's panel")?;
    let (o, id) = Opts::parse_id(args, &["window"], &["attach"], "panel ID [--window PID] [--attach]")?;
    let win = || o.opt_num::<u32>("window", "Use panel ID --window PID, the process id of the editor window's extension host");
    let attach = o.has("attach");
    match db.provider(id).context("Unknown task")?.as_str() {
        "codex" => if attach { codex_panel::run_attach(db, id, win()?) } else { codex_panel::run(db, id, win()?) },
        "grok" => {
            let pid = win()?.context("Use panel ID --window PID for a Grok panel task")?;
            if attach { grok_panel::run_attach(db, id, pid) } else { grok_panel::run(db, id, pid) }
        }
        _ => if attach { panel::run_attach(db, id) } else { panel::run(db, id) },
    }
}

fn cmd_adopt(db: &mut Board, args: &[OsString]) -> Result<()> {
    user_only("adopts a running session onto the board")?;
    home::require(db)?;
    let usage = "adopt --provider P --session S [--place PL] [--state running|needs-input|review] [--title T] [--cwd DIR] [--account A] [--transcript PATH] [--pid N] [--json]";
    let o = Opts::parse_empty(args, &["provider", "session", "place", "state", "title", "cwd", "account", "transcript", "pid"], &["json"], usage)?;
    let provider = o.get("provider").context("Use --provider claude|codex|grok|antigravity")?;
    let session = o.get("session").context("Use --session SESSION_ID")?;
    let place = o.get("place").unwrap_or_else(|| if provider == "antigravity" { "panel".to_owned() } else { "terminal".to_owned() });
    let status = o.get("state").unwrap_or_else(|| "running".to_owned());
    let pid = o.opt_num::<u32>("pid", "Use --pid N")?;
    let res = db.adopt_session(&crate::board::AdoptRequest {
        provider, session, place, status,
        title: o.get("title"), cwd: o.get("cwd"), account: o.get("account"), transcript: o.get("transcript"), pid,
    })?;
    emit(o.has("json"), &res, || match &res {
        crate::board::AdoptResult::AlreadyLive { id } => format!("#{id} is already live"),
        crate::board::AdoptResult::NeedsAttach { id, created } => format!("#{id} ready to attach{}", if *created { " (added)" } else { "" }),
        crate::board::AdoptResult::Adopted { id } => format!("#{id} adopted"),
        crate::board::AdoptResult::Updated { id } => format!("#{id} updated"),
        crate::board::AdoptResult::Reactivated { id } => format!("#{id} reactivated"),
        crate::board::AdoptResult::Unchanged { id } => format!("#{id} unchanged"),
        crate::board::AdoptResult::Dismissed => "Session was dismissed".to_owned(),
        crate::board::AdoptResult::FoldedWorker { coordinator_session, coordinator_task } => match coordinator_task {
            Some(cid) => format!("Folded swarm worker into #{cid} ({coordinator_session})"),
            None => format!("Skipped swarm worker (coordinator {coordinator_session})"),
        },
    })
}

fn cmd_report(db: &mut Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse_empty(args, &[], &["json"], "report [--json]")?;
    let report = recall::report(db)?;
    emit(o.has("json"), &report, || recall::table(&report))
}

fn cmd_prompts(db: &mut Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &["id", "name", "description", "prompt", "prompt-file", "context", "subject", "subject-file"], &["json", "on", "off"])?;
    match o.rest_strs()[..] {
        [] => {
            let all = prompts::list()?;
            if o.has("json") { println!("{}", serde_json::to_string(&all)?); return Ok(()); }
    emit(false, &all, || {
                if all.is_empty() { return "No saved prompts. Save one with  entomatica prompts save --name N --prompt T".to_owned(); }
                all.iter().flat_map(|one| std::iter::once(format!("{:<24} {}{}{}", one.id, one.name,
                    if one.context == "none" { String::new() } else { format!("  (context: {})", one.context) },
                    if one.enabled { "" } else { "  (off)" }))
                    .chain((!one.description.is_empty()).then(|| format!("{:<24} {}", "", one.description)))).collect::<Vec<_>>().join("\n")
            })
        }
        ["save"] => {
            user_only("saves a prompt")?;
            o.exclusive("on", "off", "Use --on or --off, not both")?;
            let id = prompts::save(prompts::Change { id: o.get("id"), name: o.get("name"), description: o.get("description"), prompt: o.text("prompt")?, context: o.get("context"), enabled: o.has("on").then_some(true).or_else(|| o.has("off").then_some(false)) })?;
            println!("Saved prompt {id}");
            Ok(())
        }
        ["delete", id] => { user_only("deletes a saved prompt")?; prompts::delete(id)?; println!("Deleted the saved prompt {id}"); Ok(()) }
        ["build", id] => { let built = prompts::build(db, id, &o.text("subject")?.unwrap_or_default())?; emit(o.has("json"), &built, || jstr(&built, "text").to_owned()) }
        _ => bail!("Use prompts [--json], prompts save ..., prompts build ID [--subject T] or prompts delete ID"),
    }
}

fn cmd_handoffs(db: &mut Board, args: &[OsString]) -> Result<()> {
    let o = Opts::parse(args, &["show"], &["json"])?;
    match (o.rest_strs().as_slice(), o.get("show")) {
        ([], None) => {
            let rows = handoff::rows(db)?;
            emit(o.has("json"), &rows, || {
                if rows.is_empty() { return format!("No handoff docs in {}.", handoff::dir(&db.project).display()); }
                rows.iter().flat_map(|r| {
                    let mut said = Vec::new();
                    if let Some(t) = r["task"].as_u64() { said.push(format!("started as #{t} ({})", jstr(r, "state"))); }
                    if let Some(t) = r["by"].as_u64() { said.push(format!("written by #{t}")); }
                    let mut v = vec![format!("{}  {}", jstr(r, "day"), jstr(r, "name")), format!("            {}", jstr(r, "title"))];
                    if !said.is_empty() { v.push(format!("            {}", said.join(", "))); }
                    v
                }).collect::<Vec<_>>().join("\n")
            })
        }
        ([], Some(name)) => {
            let doc = handoff::named(&db.project, &name)?;
            let (prompt, section) = handoff::prompt_of(&doc.file, &fs::read_to_string(&doc.file).with_context(|| format!("Cannot read {}", doc.file.display()))?);
            emit(o.has("json"), &json!({ "name": doc.name, "title": doc.title, "section": section, "prompt": prompt }), || prompt.clone())
        }
        (["archive", name], None) => { user_only("moves a handoff doc out of the list")?; let (from, to) = handoff::archive(db, name)?; println!("Moved {from} to {to}. Nothing was committed."); Ok(()) }
        _ => bail!("Use handoffs [--json], handoffs --show NAME [--json] or handoffs archive NAME"),
    }
}

fn cmd_continue(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (o, id) = Opts::parse_id(
        args, &["handoff", "account", "provider", "model", "effort", "permission", "place", "prompt", "prompt-file"],
        &["no-handoff", "next", "check", "fallback-model"],
        "continue ID [--handoff NAME | --no-handoff] [--next [--check] | --account A] [--provider P] [--model M] [--effort E] [--permission PERM] [--place PLACE] [--prompt T | --prompt-file F]",
    )?;
    if !o.has("check") { user_only("continues a task in a new conversation")?; }
    let task = db.task(id)?;
    ensure!(task.attempt > 0, "Task #{id} has never run. Start it with  entomatica start {id}");
    ensure!(!o.has("check") || o.has("next"), "--check goes with --next");
    ensure!(!(o.has("next") && (o.given("account") || o.given("provider"))), "Use --next, or name the sign-in or the provider, not both");
    let before = json_fact(db, id, "continue")?.filter(|c| c["attempt"].as_u64() == Some(u64::from(task.attempt) + 1))
        .map(|c| (jstr(&c["from"], "provider").to_owned(), jstr(&c["from"], "account").to_owned())).unwrap_or_else(|| (task.provider.clone(), task.account.clone()));
    let now = now_u64();
    let mut limited: Vec<(String, u64)> = json_fact(db, id, "limited_on")?.and_then(|k| k.as_object().cloned())
        .map(|k| k.into_iter().filter_map(|(d, at)| Some((d, at.as_u64()?))).filter(|(_, at)| now.saturating_sub(*at) < usage::PASSED_OVER).collect()).unwrap_or_default();
    let limit_fact = json_fact(db, id, "limit")?.filter(|v| v["kind"] != "billing");
    let limit_text = limit_fact.as_ref().and_then(|v| v["text"].as_str());
    let moved = if o.has("next") {
        let from = limits::of(&before.0, &before.1).unwrap_or_else(|_| "\u{0}".to_owned());
        let (found, passed) = usage::next(&before.0, &from, &task.model, &limited);
        if o.has("check") {
            let fb = usage::fallback(&before.0, &before.1, &task.model, limit_text).map(|f| json!({ "model": f.model, "from": f.from, "why": f.why }));
            println!("{}", json!({
                "task": id, "provider": before.0, "from": before.1,
                "next": found.as_ref().map(|s| json!({ "account": s.account, "called": usage::called(s) })),
                "passed": passed.iter().map(|(n, why)| json!({ "called": n, "why": why })).collect::<Vec<_>>(), "fallback": fb,
            }));
            return Ok(());
        }
        let Some(found) = found else {
            let why: Vec<String> = passed.iter().map(|(n, w)| format!("{n}: {w}")).collect();
            bail!("No other {} sign-in can take #{id} now.{} See  entomatica account list", before.0, if why.is_empty() { String::new() } else { format!(" {}.", why.join("; ")) });
        };
        Some((found, from))
    } else { None };
    ensure!(matches!(task.state.as_str(), "review" | "failed" | "queued"), "Task #{id} is {}. A task is continued once its session has ended and before it is done", task.state);
    o.exclusive("handoff", "no-handoff", "Use --handoff or --no-handoff, not both")?;
    let opt_provider = o.opt_enum("provider", &PROVIDERS, "provider", false)?;
    let doc = match (o.get("handoff"), o.has("no-handoff")) {
        (Some(name), _) => Some(handoff::named(&db.project, &name)?),
        (None, true) => None,
        (None, false) => db.fact(id, "handoff")?.and_then(|p| handoff::named(&db.project, &p).ok()),
    };
    let provider = opt_provider.filter(|p| *p != task.provider);
    let account = match (&moved, o.get("account"), &provider) {
        (Some((s, _)), ..) => Some(s.account.clone()),
        (None, Some(a), _) => Some(a),
        (None, None, Some(_)) if !task.account.is_empty() => Some(String::new()),
        _ => None,
    }.filter(|a| *a != task.account);
    if let Some((_, from)) = &moved {
        if limit_fact.is_some() && !limited.iter().any(|(d, _)| d == from) { limited.push((from.clone(), now)); }
    }
    let next = (provider.clone().unwrap_or_else(|| task.provider.clone()), account.clone().unwrap_or_else(|| task.account.clone()));
    let switched = next != before;
    let (permission, place) = (o.opt_enum("permission", &PERMISSIONS, "permission", true)?, o.opt_enum("place", &PLACES, "place", false)?);
    let prompt = match o.text("prompt")? { Some(t) => { ensure!(!t.trim().is_empty(), "The continuation prompt cannot be empty"); t } None => handoff::continuation(db, id, doc.as_ref(), switched)? };
    let model = if o.has("fallback-model") {
        ensure!(!(o.has("next") || o.given("account") || o.given("provider") || o.given("model")), "--fallback-model cannot be combined with --next, --account, --provider or --model");
        let fb = usage::fallback(&before.0, &before.1, &task.model, limit_text).context("No smaller Claude model family has headroom on this sign-in")?;
        println!("{}", fb.why);
        Some(fb.model.to_owned())
    } else { o.get("model") };
    let mode = if switched { "switch" } else { "fresh" };
    let fields = Fields { provider, account, model, effort: o.get("effort"), permission, place, ..Fields::default() };
    db.at_once(|db| {
        if moved.is_some() { db.set_fact(id, "limited_on", &Value::Object(limited.iter().map(|(d, at)| (d.clone(), json!(at))).collect()).to_string())?; }
        db.edit(id, None, &fields)?;
        if task.state != "queued" { db.change(id, "requeue")?; }
        db.set_session(id, "")?;
        db.set_fact(id, "continue", &json!({ "attempt": task.attempt + 1, "prompt": prompt, "mode": mode, "handoff": doc.as_ref().map(|d| forward(&d.file)), "at": now, "from": { "provider": before.0, "account": before.1 } }).to_string())?;
        db.record(id, "continue", &json!({ "mode": mode, "handoff": doc.as_ref().map(|d| d.name.clone()), "from": before.1, "to": next.1, "next": moved.is_some() }).to_string())
    })?;
    horizon::observe_control_warn(db, id, if switched { "task_switched" } else { "task_continued" });
    println!("#{id} is queued to carry on in a new conversation{}, from {}. Start it with  entomatica start {id}",
        match (switched, next.1.as_str()) { (false, _) => String::new(), (true, "") => format!(" on {}'s own sign-in", next.0), (true, n) => format!(" on {n}") },
        doc.as_ref().map_or_else(|| "its last answer".to_owned(), |d| format!("docs/handoffs/{}", d.name)));
    if db.unschedule(id, "cancelled: the task is carried on in a new conversation")? { println!("Its scheduled start was cancelled. Schedule it again with  entomatica schedule {id} --after-reset"); }
    point_out_task(&db.task(id)?);
    Ok(())
}

fn cmd_state_change(db: &mut Board, cmd: &str, args: &[OsString]) -> Result<()> {
    match cmd {
        "resolve" => user_only("confirms a lost session has stopped")?,
        "requeue" => user_only("requeues a task")?,
        _ => {}
    }
    let (v, s): (&[&str], &[&str]) = match cmd { "requeue" => (&[], &["fresh"]), "done" => (&["evidence"], &["pass", "miss"]), _ => (&[], &[]) };
    let (o, id) = Opts::parse_id(args, v, s, &format!("{cmd} ID"))?;
    let caller = own_checked()?;
    if cmd == "done" {
        home::require(db)?;
        if let Some(me) = caller {
            db.delegator(me, id)?;
            db.acting(me, id, "marks a task done")?;
            let task = db.task(id)?;
            ensure!(!task.isolated, "Task #{id} has an isolated worktree. Close it with  entomatica close {id}  instead of done");
        }
    }
    let (verdict, evidence) = if cmd == "done" { verdict_opts(&o)? } else { (None, None) };
    if verdict.is_some() { user_only("grades a task")?; }
    let pre_wt = (cmd == "done" && db.conn().query_row("SELECT isolated FROM tasks WHERE id=?1", [id], |r| r.get::<_, bool>(0)).unwrap_or(false)).then(|| session::folder(&db.project, id));
    let status = db.change(id, cmd)?;
    if o.has("fresh") { db.set_session(id, "")?; println!("#{id} moved to {status}. Its next start is a new conversation"); } else { println!("#{id} moved to {status}"); }
    if cmd == "requeue" { horizon::observe_control_warn(db, id, "task_requeued"); }
    if cmd == "done" {
        if let Some(me) = caller {
            db.acted(me, id, &format!("Marked #{id} done"), &format!("Marked done by #{me} under its delegation"))?;
        }
        horizon::capture_outcome_warn(db, id, "done", verdict, evidence.as_deref(), pre_wt.as_deref());
        finish::context_write_back(db, id);
        handoff_left(db, id);
        plan_ended(db, id);
    }
    Ok(())
}

fn cmd_merge_discard(db: &mut Board, is_merge: bool, args: &[OsString]) -> Result<()> {
    user_only(if is_merge { "merges a task's work into the project" } else { "removes a task's folder and branch" })?;
    let (o, id) = Opts::parse_id(args, &["evidence"], if is_merge { &["pass", "miss"] } else { &["force", "pass", "miss"] },
        if is_merge { "merge ID [--pass|--miss] [--evidence TEXT]" } else { "discard ID [--force] [--pass|--miss] [--evidence TEXT]" })?;
    let (verdict, evidence) = verdict_opts(&o)?;
    let res = if is_merge { session::merge_with_review(db, id, verdict, evidence.as_deref()) } else { session::discard_with_review(db, id, o.has("force"), verdict, evidence.as_deref()) };
    if let Err(e) = res { faults::note(db, if is_merge { "merge" } else { "discard" }, Some(id), "", &format!("{e:#}")); return Err(e); }
    Ok(())
}

fn cmd_finish(db: &mut Board, args: &[OsString]) -> Result<u8> {
    user_only("finishes a task: it commits, merges and removes a folder in the user's name")?;
    home::require(db)?;
    let (o, id) = Opts::parse_id(args, &["message", "check-timeout", "evidence"],
        &["push", "skip-checks", "pause", "stop", "pr-on-reject", "verbose", "kill-helpers", "keep-worktree", "pass", "miss"],
        "finish ID [--push] [--pr-on-reject] [--stop] [--kill-helpers] [--keep-worktree] [--verbose] [--check-timeout N] [--message T] [--skip-checks] [--pass|--miss] [--evidence TEXT]")?;
    let (verdict, evidence) = verdict_opts(&o)?;
    let outcome = finish::finish(db, id, &finish::Options {
        push: o.has("push"), message: o.get("message"), skip_checks: o.has("skip-checks"),
        timeout_secs: parse_check_timeout(o.get("check-timeout"))?.or_else(|| finish::check_timeout_secs(db)),
        stop_running: o.has("stop"), pr_on_reject: o.has("pr-on-reject"), verbose: o.has("verbose"),
        kill_helpers: o.has("kill-helpers"), keep_worktree: o.has("keep-worktree"), verdict: verdict.map(str::to_owned), evidence,
    });
    if outcome.is_ok() { handoff_left(db, id); plan_ended(db, id); }
    paused(o.has("pause"), outcome.map(|()| 0))
}

fn cmd_check(db: &mut Board, args: &[OsString]) -> Result<u8> {
    user_only("runs a task's checks: they are commands run in the user's name")?;
    let o = Opts::parse(args, &["timeout"], &["pause", "catalogue", "json"])?;
    if o.has("catalogue") {
        ensure!(o.rest.is_empty(), "Use check --catalogue [--json]");
        let presets = finish::load_catalogue(&db.project)?;
        emit(o.has("json"), &presets, || if presets.is_empty() { "No check presets in .entomatica/checks.json".to_owned() } else {
            presets.iter().map(|p| if p.description.is_empty() { format!("{}  {}", p.name, p.command) } else { format!("{}  {}  — {}", p.name, p.command, p.description) }).collect::<Vec<_>>().join("\n")
        })?;
        return paused(o.has("pause"), Ok(0));
    }
    let (id, timeout) = (target(o.one("check ID [--timeout N] | check --catalogue [--json]")?)?, parse_check_timeout(o.get("timeout"))?);
    let outcome = (if timeout.is_some() {
        let folder = if db.task(id)?.isolated {
            ensure!(session::folder(&db.project, id).try_exists()?, "Task #{id} has no folder. It has not been started, or its folder was removed");
            session::own_folder(&db.project, id)?
        } else { db.project.clone() };
        finish::run_checks_with_timeout(db, id, &folder, timeout)
    } else { finish::check(db, id) }).map(|p| u8::from(!p));
    if let Err(err) = &outcome { faults::note(db, "check", Some(id), "", &format!("{err:#}")); }
    paused(o.has("pause"), outcome)
}

fn cmd_delete(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (_, id) = Opts::parse_id(args, &[], &[], "delete ID")?;
    if let Some(me) = own_checked()? {
        db.delegator(me, id)?;
        db.acting(me, id, "deletes a task")?;
        db.delete_opened(me, id)?;
        println!("#{id} deleted. It had never run, so it had no work to lose.");
        return Ok(());
    }
    let tombstone = db.conn().query_row(
        "SELECT state, coalesce((SELECT value FROM facts WHERE task=tasks.id AND key='checks.state'),'') FROM tasks WHERE id=?1",
        [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).ok().map(|(state, checks)| {
        let source = db.fact(id, "source").ok().flatten().unwrap_or_else(|| "unknown".to_owned());
        let reviewed = db.fact(id, review::FACT).ok().flatten().is_some_and(|s| review::ReviewState::is_marked(&s));
        let discarded = db.conn().query_row("SELECT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind='discard')", [id], |r| r.get::<_, bool>(0)).unwrap_or(false);
        let outcome = if discarded { "discarded" } else if checks == "passed" || (state == "done" && reviewed) { "passed" } else if checks == "failed" { "failed" } else { "unverified" };
        activity::OutcomeTombstone { id, source, outcome: outcome.to_owned(), checks, reviewed, at: now_i64() }
    });
    let deleted_session: Option<String> = db.conn().query_row(
        "SELECT session FROM tasks WHERE id=?1 AND session<>''", [id], |r| r.get(0),
    ).ok();
    horizon::observe_deleted_warn(db, id);
    db.delete(id)?;
    if let Some(sid) = deleted_session {
        if let Ok(mut t) = tombstones_pref(db) {
            t.dismiss(&sid);
            if let Ok(raw) = t.to_json_string() { let _ = db.set_pref("dismissed", &raw); }
        }
    }
    if let Some(tomb) = tombstone { let _ = activity::append_tombstone(db.state_dir(), &tomb); }
    println!("#{id} deleted. Its branch and folder, if any, were left alone.");
    Ok(())
}

fn cmd_schedule(db: &mut Board, args: &[OsString]) -> Result<u8> {
    user_only("schedules a task's start")?;
    let (o, id) = Opts::parse_id(args, &["at"], &["after-reset", "cancel", "take"], "schedule ID --after-reset | --at TIME | --cancel | --take")?;
    ensure!([o.has("after-reset"), o.given("at"), o.has("cancel"), o.has("take")].into_iter().filter(|&b| b).count() == 1,
        "Use schedule ID with one of --after-reset, --at TIME, --cancel or --take");
    let at = now_u64();
    if o.has("take") {
        return Ok(match db.take_schedule(id)? {
            Taken::Yes => { println!("#{id}'s time has come and a slot is free: it is yours to start now, where it opens, as Start would. Its schedule is gone"); 0 }
            Taken::Early(w) => { println!("#{id} starts after {}. Nothing was changed", history::when(w, at)); 2 }
            Taken::NoSlot => { println!("No free slot for #{id}. Nothing was changed: ask again when a slot is free"); 3 }
            Taken::Waits(why) => { println!("{why}. Its schedule is kept"); 4 }
            Taken::Nothing => { println!("#{id} has no scheduled start: it was taken, cancelled or started already"); 5 }
        });
    }
    if o.has("cancel") {
        println!("{}", if db.unschedule(id, "cancelled by you")? { format!("#{id}'s scheduled start was cancelled. It stays queued") } else { format!("#{id} had no scheduled start") });
        return Ok(0);
    }
    let task = db.task(id)?;
    ensure!(task.state == "queued", "Only a queued task that has not started can be scheduled. #{id} is {}", task.state);
    let kept = match o.get("at") { Some(w) => schedule::at_time(&task, schedule::at(&w, at)?, at)?, None => schedule::after_reset(db, &task, at)? };
    db.schedule(id, &kept)?;
    let why = if kept["how"].as_str() == Some("after-reset") { format!(", {} of {}", jstr(&kept, "why"), jstr(&kept, "called")) } else { String::new() };
    println!("#{id} starts after {}{why}. Nothing was started: an editor window with this board open starts it once that time has come and a slot is free. Start it now with  entomatica start {id}, or cancel with  entomatica schedule {id} --cancel", history::when(kept["at"].as_u64().unwrap_or(0), at));
    Ok(0)
}

struct DryVaultBoard<'a> {
    db: &'a Board,
    overrides: Vec<(&'static str, String)>,
}
impl vault::VaultBoard for DryVaultBoard<'_> {
    fn project(&self) -> &Path { &self.db.project }
    fn pref(&self, key: &str) -> Result<Option<String>> {
        if let Some((_, v)) = self.overrides.iter().find(|(k, _)| *k == key) { return Ok(Some(v.clone())); }
        self.db.pref(key)
    }
    fn is_trusted(&self) -> Result<bool> { home::trusted(self.db) }
}

fn cmd_vault(db: &Board, args: &[OsString]) -> Result<()> {
    user_only("configures or runs the encrypted vault destination")?;
    let (verb, mut raw) = (args.first().and_then(|s| s.to_str()).unwrap_or("show"), args);
    if !raw.is_empty() { raw = &raw[1..]; }
    match verb {
        "show" => {
            let o = Opts::parse(raw, &[], &["json"])?;
            ensure!(o.rest.is_empty(), "vault show takes no arguments");
            match vault::load_config(db)? {
                Some(d) => print_pretty(&d),
                None if o.has("json") => print_pretty(&json!({ "configured": false })),
                None => { println!("No vault configured. Use  entomatica vault set --command CMD --target TARGET"); Ok(()) }
            }
        }
        "set" => {
            let o = Opts::parse(raw, &["command", "target", "name", "args", "verify-args", "timeout"], &[])?;
            let mut overrides = vec![(vault::PREF_COMMAND, o.req("command", "Give --command CMD")?), (vault::PREF_TARGET, o.req("target", "Give --target TARGET")?)];
            for (f, k) in [("name", vault::PREF_NAME), ("args", vault::PREF_ARGS), ("verify-args", vault::PREF_VERIFY_ARGS), ("timeout", vault::PREF_TIMEOUT_SECONDS)] { if let Some(v) = o.get(f) { overrides.push((k, v)); } }
            let _ = vault::load_config(&DryVaultBoard { db, overrides: overrides.clone() })?;
            db.set_prefs_atomic(&overrides.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>())?;
            println!("Vault configured for {}.", db.project.display());
            Ok(())
        }
        "clear" => { db.clear_prefs_atomic(&[vault::PREF_COMMAND, vault::PREF_TARGET, vault::PREF_NAME, vault::PREF_ARGS, vault::PREF_VERIFY_ARGS, vault::PREF_TIMEOUT_SECONDS])?; println!("Vault configuration cleared."); Ok(()) }
        "upload" | "verify" => {
            let is_up = verb == "upload";
            let (o, id) = Opts::parse_id(raw, &[], if is_up { &["json", "again"] } else { &["json"] }, &format!("vault {verb} ID{}", if is_up { " [--again]" } else { "" }))?;
            db.known(id)?;
            let dest = vault::load_config(db)?.context("No vault configured")?;
            let mode = if o.has("json") { vault::RunMode::Captured } else { vault::RunMode::Visible };
            let rec = if is_up {
                let branch = session::read_git(&db.project, &["symbolic-ref", "--short", "HEAD"]).map(|s| s.trim().to_owned()).unwrap_or_default();
                let head = session::read_git(&db.project, &["rev-parse", "HEAD"]).map(|s| s.trim().to_owned()).context("Reading git HEAD for vault upload")?;
                ensure!(!head.is_empty(), "Cannot determine git HEAD commit for vault upload");
                let prior = if o.has("again") { None } else { db.fact(id, "vault")?.and_then(|s| serde_json::from_str::<vault::VaultRecord>(&s).ok()) };
                if let Some(prev) = prior.as_ref() {
                    let merged = !prev.sha.is_empty() && session::git(&db.project).args(["merge-base", "--is-ancestor", &prev.sha, &head]).status().is_ok_and(|s| s.success());
                    if let Some(q) = vault::check_before_retry(prev, &dest, &head, merged) {
                        let why = match q { vault::VaultQuestion::DestinationChanged { .. } => "vault destination changed since the last run", vault::VaultQuestion::BranchMoved { .. } => "branch moved since the last recorded upload", vault::VaultQuestion::UncertainLastRun { .. } => "last vault upload outcome is uncertain; run vault verify first" };
                        bail!("Refusing blind retry: {why}. To upload the project's branch as it is now all the same:  entomatica vault upload {id} --again");
                    }
                }
                let mut rec = prior.unwrap_or_else(|| vault::VaultRecord::pending(&dest, &branch, &head, context_store::utc_now_iso()));
                let run = vault::execute_upload_with(db, &dest, &mut rec, mode, &context_store::utc_now_iso(), |f| db.set_fact(id, "vault", &serde_json::to_string(f)?));
                if run.is_err() { db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?; }
                run?;
                rec
            } else {
                let mut rec: vault::VaultRecord = db.fact(id, "vault")?.context("No vault upload recorded for this task").and_then(|s| serde_json::from_str(&s).context("Invalid vault record"))?;
                vault::execute_verify(db, &dest, &mut rec, mode, &context_store::utc_now_iso())?;
                rec
            };
            db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?;
            emit(o.has("json"), &rec, || vault::format_status(&rec))
        }
        other => bail!("Unknown vault subcommand {other}. Use show, set, clear, upload or verify"),
    }
}

fn cmd_context(db: &Board, args: &[OsString]) -> Result<()> {
    user_only("reads or links external context stores")?;
    let (group, sub, rest) = (args.first().and_then(|s| s.to_str()).unwrap_or(""), args.get(1).and_then(|s| s.to_str()).unwrap_or(""), if args.len() > 2 { &args[2..] } else { &[] });
    // The number of a task that is not there may be the next one's, which would then have the link.
    if sub == "link" || (group, sub) == ("obsidian", "create") { if let Some(id) = rest.first().and_then(|s| s.to_str()).and_then(|s| target(s).ok()) { db.known(id)?; } }
    let set_link = |id: u32, link: &context_store::ContextLink, msg: String| -> Result<()> { db.set_fact(id, "context", &serde_json::to_string(link)?)?; println!("{msg}"); Ok(()) };
    match (group, sub) {
        ("obsidian", "scan") => {
            let o = Opts::parse(rest, &["folder"], &["json"])?;
            let scan = context_store::scan_vault(&PathBuf::from(o.req("folder", "Give --folder DIR")?), &context_store::ScanOptions::default())?;
            emit(o.has("json"), &scan, || format!("{} notes found{}", scan.notes.len(), if scan.truncated { " (truncated)" } else { "" }))
        }
        ("obsidian", "link") => {
            let (o, id) = Opts::parse_id(rest, &["folder", "note"], &["write-back"], "context obsidian link ID --folder DIR --note PATH [--write-back]")?;
            let folder = PathBuf::from(o.req("folder", "Give --folder DIR")?);
            let note = o.req("note", "Give --note PATH")?;
            let _ = context_store::resolve_note_path(&context_store::ObsidianLink { folder: folder.clone(), note: note.clone() })?;
            set_link(id, &context_store::ContextLink::Obsidian { folder, note, write_back: o.has("write-back") }, format!("Linked Obsidian note to task #{id}."))
        }
        ("obsidian", "create") => {
            let (o, id) = Opts::parse_id(rest, &["folder", "title", "prompt", "prompt-file"], &["write-back"], "context obsidian create ID --folder DIR --title T")?;
            let obs = context_store::create_obsidian_note(&PathBuf::from(o.req("folder", "Give --folder DIR")?), &o.req("title", "Give --title T")?, &o.text("prompt")?.unwrap_or_default())?;
            let msg = format!("Created and linked Obsidian note {} to task #{id}.", obs.note);
            set_link(id, &context_store::ContextLink::Obsidian { folder: obs.folder, note: obs.note, write_back: o.has("write-back") }, msg)
        }
        ("asana", "workspaces") => print_pretty(&asana_client()?.workspaces()?),
        ("asana", "projects") => print_pretty(&asana_client()?.projects(&Opts::parse(rest, &["workspace"], &[])?.req("workspace", "Give --workspace GID")?)?),
        ("asana", "tasks") => print_pretty(&asana_client()?.open_tasks(&Opts::parse(rest, &["project"], &[])?.req("project", "Give --project GID")?)?),
        ("asana", "link") => {
            let (o, id) = Opts::parse_id(rest, &["task", "project", "name", "url"], &["write-back"], "context asana link ID --task GID [--write-back]")?;
            let task_gid = o.req("task", "Give --task GID")?;
            let valid_gid = |g: &str| !g.is_empty() && g.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            ensure!(valid_gid(&task_gid), "Invalid Asana task gid.");
            let project_gid = o.get("project");
            if let Some(pg) = &project_gid { ensure!(valid_gid(pg), "Invalid Asana project gid."); }
            set_link(id, &context_store::ContextLink::Asana { task_gid, project_gid, name: o.get("name"), url: o.get("url"), write_back: o.has("write-back") }, format!("Linked Asana task to task #{id}."))
        }
        ("obsidian" | "asana", "unlink") => { let (_, id) = Opts::parse_id(rest, &[], &[], "context obsidian|asana unlink ID")?; db.set_fact(id, "context", "")?; println!("Removed context link from task #{id}."); Ok(()) }
        _ => bail!("Use context obsidian scan|link|create|unlink or context asana workspaces|projects|tasks|link|unlink"),
    }
}

fn cmd_review(db: &mut Board, args: &[OsString]) -> Result<()> {
    use review::{ReviewChoice, ReviewState, Side};
    ensure!(!args.is_empty(), "Use review diff|mark|note|notes|clear|task|evidence ID");
    let verb = args[0].to_string_lossy().into_owned();
    let (o, id) = Opts::parse_id(&args[1..], &["file", "line", "side", "text", "text-file", "remove", "rev", "provider", "model", "account", "effort", "pr-file"], &["json", "message", "send"], "review VERB ID")?;
    let (task, proj) = (db.task(id)?, db.project.clone());
    let state = ReviewState::from_fact(db.fact(id, review::FACT)?.as_deref())?;
    let diff = |state: &ReviewState| -> Result<review::ReviewDiffSummary> {
        ensure!(task.isolated, "Task #{id} works in the project folder; it has no branch diff to review");
        let f = session::folder(&proj, id);
        review::review_since_last(&proj, f.try_exists()?.then_some(f).as_deref(), "HEAD", &format!("entomatica/{id}"), state)
    };
    // The page and a terminal can both be at it: what is changed is what is there now.
    fn update(db: &mut Board, id: u32, f: impl FnOnce(&mut ReviewState) -> Result<()>) -> Result<ReviewState> {
        db.at_once(|db| {
            let mut now = ReviewState::from_fact(db.fact(id, review::FACT)?.as_deref())?;
            f(&mut now)?;
            db.set_fact(id, review::FACT, &now.to_fact()?)?;
            Ok(now)
        })
    }
    match verb.as_str() {
        "diff" => { let s = diff(&state)?; let mut v = serde_json::to_value(&s)?; v["notes"] = serde_json::to_value(&state.notes)?; emit(o.has("json"), &v, || format!("{}\n{}\n{}", s.label, s.patch, s.local_patch)) }
        "mark" => {
            user_only("marks a review")?;
            let s = diff(&state)?;
            if let Some(rev) = o.get("rev") { ensure!(rev == s.head, "The task moved on since this review was opened. Reopen it"); }
            update(db, id, |state| review::mark_reviewed(state, &s, review::now()))?;
            println!("Marked {} reviewed for #{id}.", &s.head[..10.min(s.head.len())]);
            Ok(())
        }
        "note" => {
            user_only("adds or removes review notes")?;
            let state = if let Some(n) = o.get("remove") {
                let gone = n.parse()?;
                update(db, id, |state| { ensure!(state.remove_note(gone), "No note {n}"); Ok(()) })?
            } else {
                let (line, side, text) = (o.req("line", "Use --line N")?.parse::<u32>()?, Side::parse(&o.get("side").unwrap_or_else(|| "new".into()))?, o.text("text")?.context("Use --text or --text-file")?);
                let file = o.req("file", "Use --file F")?;
                update(db, id, |state| state.add_note(&file, line, side, &text, review::now()).map(|_| ()))?
            };
            if o.has("json") { println!("{}", state.to_fact()?); }
            Ok(())
        }
        "notes" => if o.has("message") || o.has("send") {
            if o.has("send") { user_only("sends review notes to a task")?; }
            let text = review::format_notes_for_send(&state.notes, Some(&diff(&state)?))?;
            if o.has("send") { 
                leave(db, id, &text)?;
                // One added meanwhile was not sent, so it stays.
                update(db, id, |now| { for n in &state.notes { now.remove_note(n.id); } Ok(()) })?;
                println!("Sent review notes to #{id}.");
            } else { println!("{text}"); }
            Ok(())
        } else { print_pretty(&state.notes) },
        "clear" => { user_only("clears a review")?; update(db, id, |state| { state.clear(); Ok(()) }).map(|_| ()) }
        "task" => {
            let choice = ReviewChoice { provider: o.get("provider"), model: o.get("model"), account: o.get("account"), effort: o.get("effort") };
            let (spec, caller) = (review::review_task_spec(id, &task.title, &format!("entomatica/{id}"), &diff(&state)?, &choice)?, own_checked()?);
            let mut parent = None;
            if let Some(me) = caller { let _ = db.maybe_auto_delegate(me)?; ensure!(db.under_grant(me)?.is_some(), "Only the user or a session with delegation can add a review task"); parent = Some(me); }
            let added = db.add(Some(&spec.title), true, spec.isolated, &Fields { prompt: Some(spec.prompt), provider: spec.provider, model: spec.model, account: spec.account, effort: spec.effort, permission: Some(spec.permission), parent, source: Some(caller_source(caller)), opener: caller, ..Fields::default() })?;
            emit(o.has("json"), &json!({ "id": added, "reviews": id, "started": false }), || format!("Added #{added}, a read-only review of #{id}. It has not started: entomatica start {added}"))
        }
        "evidence" => {
            let (changes, checks, results) = (finish::changes(db, id)?, finish::commands(db, id)?.len(), json_fact(db, id, "checks.results")?);
            let pr_val = o.get("pr-file").map(|f| -> Result<Value> { Ok(serde_json::from_str(&read_text_file_safe(&f, "--pr-file")?)?) }).transpose()?;
            println!("{}", review::review_evidence(&changes, db.fact(id, "checks.state")?.as_deref(), checks, results.as_ref(), pr_val.as_ref(), &state));
            Ok(())
        }
        other => bail!("Unknown review verb {other:?}. Use diff, mark, note, notes, clear, task or evidence"),
    }
}

fn cmd_park_sweep(db: &mut Board, is_park: bool, args: &[OsString]) -> Result<()> {
    user_only(if is_park { "stops running sessions" } else { "removes orphan worktrees and branches" })?;
    let o = Opts::parse(args, &["confirm"], if is_park { &["json"] } else { &["json", "allow-unmerged"] })?;
    let tasks = db.snapshot()?.tasks;
    let (entries, as_json, confirm) = (task_entries(db, tasks)?, o.has("json"), o.get("confirm"));
    if is_park {
        let plan = setup::park_plan(&entries, &setup::ParkOptions::default());
        let Some(tok) = confirm else { return emit(as_json, &plan, || plan.summary_text()); };
        home::require(db)?;
        let out = setup::execute_park_plan(&plan, &setup::ConfirmAction::yes(tok), |e| if db.task(e.id)?.held { attach::stop(db, e.id) } else { db.ask_stop(e.id).map(|_| ()) })?;
        emit(as_json, &out, || out.summary_text())
    } else {
        let plan = setup::sweep_plan(&db.project, &entries, &setup::SweepOptions { now_secs: now_i64(), ..setup::SweepOptions::default() })?;
        let Some(tok) = confirm else { return emit(as_json, &plan, || plan.summary_text()); };
        let mut c = setup::ConfirmAction::yes(tok);
        c.allow_unmerged_branches = o.has("allow-unmerged");
        let out = setup::execute_sweep_plan(&db.project, &plan, &c)?;
        emit(as_json, &out, || out.summary_text())
    }
}

fn cmd_alias(db: &mut Board, cmd: &str, args: &[OsString]) -> Result<u8> {
    match setup::resolve_cli_alias(cmd, &raw_args(args))? {
        Some(setup::CliAlias::Focus { id }) => {
            user_only("watches and types into a session")?;
            if db.task(id)?.held { return attach::attach(db, id); } else { print_pretty(&db.detail(id, false)?)?; }
        }
        Some(setup::CliAlias::Rename { id, title }) => {
            user_only("renames a task")?;
            db.edit(id, Some(&title), &Fields::default())?;
            println!("Renamed #{id} to {title}.");
        }
        Some(setup::CliAlias::StatusLine { id, json }) => {
            let (now_ts, tasks) = (now_i64(), match id { Some(one) => vec![db.task_readonly(one)?], None => db.snapshot_readonly()?.tasks });
            let lines: Vec<String> = tasks.into_iter().map(|t| setup::format_status_line(&setup::StatusLineInput {
                id: t.id, title: t.title, state: t.state, group: t.group.to_owned(), since: t.turned.unwrap_or(t.updated),
                checks: (!t.checks.is_empty()).then_some(t.checks), asks: (t.attention == "asked").then_some(true),
                quiet_minutes: (t.flag == "quiet").then(|| now_ts.saturating_sub(t.updated) as u64 / 60),
                repeating: (t.flag == "paused_repeating").then(|| t.flag.clone()),
                doing: (!t.line.is_empty()).then_some(t.line), last_reply: None, chips: Vec::new(),
            }, now_ts)).collect();
            emit(json, &lines, || lines.join("\n"))?;
        }
        None => bail!("Unknown alias {cmd}"),
    }
    Ok(0)
}

fn cmd_chat(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (raw, caller) = (raw_args(args), own_checked()?);
    if raw.first().map(String::as_str) == Some("read") && !db.state_dir().join(chat::CHAT_FILE).exists() {
        let parsed = crate::util::cli::CliArgs::parse(&raw[1..], &["--since", "--limit"])?;
        if let Err(e) = parsed.reject_unknown(&["--since", "--limit", "--priority", "--mine", "--json"]) {
            bail!("chat read: {}", e.to_string().replacen("Unknown option", "unknown option", 1));
        }
        if let Some(s) = parsed.opt("--since") { s.parse::<i64>()?; }
        let _ = parsed.opt_u32("--limit")?;
        println!("{}", if parsed.has("--json") { "[]" } else { "No chat messages." });
        return Ok(());
    }
    let conn = chat::open(db.state_dir())?;
    let cards: Vec<_> = db.task_summaries()?.into_iter().map(|(id, title, parent, state)| chat::ChatCard { id, title, parent, closed: state == "done" }).collect();
    let (out, notices) = chat::cli(&conn, &cards, caller, &raw)?;
    println!("{out}");
    // What became of the notices is no part of an answer in JSON.
    let json = raw.iter().take_while(|a| *a != "--").any(|a| a == "--json");
    for (to, text) in notices {
        match left_for(db, to, &text) { Ok(said) if json => eprintln!("{said}"), Ok(said) => println!("{said}"), Err(_) => {} }
    }
    Ok(())
}

fn cmd_claim(db: &mut Board, cmd: &str, args: &[OsString]) -> Result<()> {
    let (mut raw, caller) = (vec![cmd.to_owned()], own_checked()?);
    raw.extend(raw_args(args));
    // F188 security gate: a session can NEVER pass --user by itself to approve or deny.
    if matches!(cmd, "approve" | "deny") && caller.is_some() && raw.iter().any(|a| a == "--user") {
        bail!("{cmd}: --user is only accepted from the user's own terminal or editor, never from an agent session. Pass --token with the user's operator token if they gave you one.");
    }
    let conn = claim::open(db.state_dir())?;
    let cards: Vec<_> = db.claim_cards()?.into_iter().map(|(id, title, parent, state, held)| claim::Card { id, title, parent, done: state == "done", active: matches!(state.as_str(), "running" | "starting") || held }).collect();
    let home_dir = home::dir()?;
    let tok_path = home_dir.join("operator-token");
    let mut op_token = read_regular_utf8_capped(&tok_path, 4096, "operator-token").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let outcome = claim::cli(&conn, &cards, caller, op_token.as_deref(), &raw);
    if let Some(ref mut tok) = op_token { zeroize_string(tok); }
    let outcome = outcome?;
    println!("{}", outcome.summary);
    for n in outcome.notices { let _ = leave(db, n.card, &n.text); }
    Ok(())
}

fn cmd_profiles(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (caller, mut raw) = (own_checked()?, raw_args(args));
    if raw.first().map(String::as_str) == Some("apply") {
        let (mut filtered, mut req_parent, mut resolved_id, mut saw_pos, mut after_dd) = (vec!["apply".to_owned()], None, None, false, false);
        let mut it = raw[1..].iter();
        while let Some(arg) = it.next() {
            if !after_dd && arg == "--" { after_dd = true; continue; }
            ensure!(!after_dd || !arg.starts_with('-'), "Put {arg} before --: after it only the task and the profile are named");
            if !after_dd {
                if arg == "--parent" { req_parent = Some(it.next().context("--parent needs a task id")?.clone()); continue; }
                if let Some(val) = arg.strip_prefix("--parent=") { req_parent = Some(val.to_owned()); continue; }
                if arg.starts_with('-') { filtered.push(arg.clone()); continue; }
            }
            if !saw_pos { saw_pos = true; let id = target(arg)?; resolved_id = Some(id); filtered.push(id.to_string()); } else { filtered.push(arg.clone()); }
        }
        if let Some(tid) = resolved_id {
            let t = db.task(tid)?;
            if let Some(req) = req_parent {
                let req_id: u32 = req.parse().with_context(|| format!("Invalid parent task id {req:?}"))?;
                ensure!(t.parent == Some(req_id), "Refusing --parent {req_id} for task #{tid}: its board parent is {:?}", t.parent);
            }
            if let Some(p) = t.parent { filtered.extend(["--parent".to_owned(), p.to_string()]); }
        } else if req_parent.is_some() { bail!("profiles apply requires TASK_ID before --parent can be checked"); }
        raw = filtered;
    }
    println!("{}", profiles::cli(&home::dir()?, Some(&db.project), caller, &raw, vault::sha256_hex)?);
    Ok(())
}

/// The tasks that earlier runs of what was approved have added, those deleted since left out.
fn ran_as(db: &Board, digest: &str) -> Result<Vec<u32>> { Ok(db.facts("plan.run")?.into_iter().filter(|(_, of)| of == digest).map(|(id, _)| id).collect()) }

fn cmd_plans(db: &mut Board, args: &[OsString]) -> Result<()> {
    let (sub, rest) = parse_sub(args, "plans list|preview|approve|run|archive|resolve-path|plan-first|dag ...")?;
    let parse_vars = |pairs: Vec<String>| -> Result<plans::Values> {
        pairs.into_iter().map(|p| { let (k, v) = p.split_once('=').with_context(|| format!("Use --var KEY=VALUE, got {p:?}"))?; Ok((k.trim().to_owned(), plans::InputValue::Text(v.to_owned()))) }).collect()
    };
    let read_setup = |o: &Opts| -> Result<plans::Setup> {
        let mut setup: plans::Setup = match o.get("setup-file") {
            Some(path) => {
                let text = read_text_file_safe(&path, "--setup-file")?;
                serde_json::from_str(strip_bom(&text)).context("The setup file is one JSON object with values, defaults, steps, order and after")?
            }
            None => plans::Setup::default(),
        };
        setup.values.extend(parse_vars(o.all("var"))?);
        Ok(setup)
    };
    match sub {
        "list" => {
            let (o, found) = (Opts::parse(rest, &[], &["json"])?, plans::find_plans(&db.project));
            emit(o.has("json"), &found, || if found.is_empty() { "No plans in .entomatica/plans.".to_owned() } else {
                found.iter().map(|p| format!("{} ({}) {}", p.name.as_deref().unwrap_or(&p.rel), if p.shared { "shared" } else { "private" }, p.about.as_deref().unwrap_or_default())).collect::<Vec<_>>().join("\n")
            })
        }
        "preview" | "approve" => {
            if sub == "approve" { user_only("approves a plan")?; }
            let o = Opts::parse(rest, &["var", "setup-file"], &["json"])?;
            let file = o.one(&format!("plans {sub} FILE [--var K=V]... [--setup-file FILE] [--json]"))?;
            let prev = plans::preview_with(&db.project, file, &read_setup(&o)?, &plans::load_checks(&db.project)?, vault::sha256_hex)?;
            if sub == "preview" { emit(o.has("json"), &prev, || prev.render()) } else {
                let snap = plans::approve(&db.project, &prev, vault::sha256_hex)?;
                emit(o.has("json"), &json!({ "snapshot": snap, "digest": prev.digest, "plan_hash": prev.plan_hash, "ran": ran_as(db, &prev.digest)? }), || format!("Approved plan {file} -> {}", snap.display()))
            }
        }
        "run" => {
            user_only("runs a plan")?;
            let o = Opts::parse(rest, &[], &["json", "again"])?;
            let snapshot = o.one("plans run SNAPSHOT_DIR [--again] [--json]")?;
            let prun = plans::run_plan(&db.project, &PathBuf::from(snapshot), &plans::load_checks(&db.project)?, vault::sha256_hex)?;
            let ran = ran_as(db, &prun.digest)?;
            ensure!(ran.is_empty() || o.has("again"), "Plan {} was run already, as {}. To queue its tasks a second time:  entomatica plans run \"{snapshot}\" --again",
                prun.name, ran.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", "));
            let mut tasks = Vec::with_capacity(prun.order.len());
            for spec in prun.order.iter().filter_map(|key| prun.specs.iter().find(|s| s.key == *key)) {
                let provider = spec.provider.as_deref().with_context(|| format!(
                    "Step \"{}\" has no agent, so nothing was queued. Choose one in Run a plan in the sidebar, or give the plan or the step a \"provider\": {}",
                    spec.step, PROVIDERS.join(", ")
                ))?;
                let refused = || format!("Step \"{}\" cannot be queued, so nothing was", spec.step);
                let fields = (|| -> Result<Fields> {
                    if !provider.is_empty() { check_enum("provider", provider, &PROVIDERS)?; }
                    if let Some(p) = spec.permission.as_deref().filter(|p| !p.is_empty()) { check_enum("permission", p, &PERMISSIONS)?; }
                    Ok(Fields {
                        prompt: Some(spec.prompt.clone()), provider: Some(provider.to_owned()),
                        account: spec.account.clone(), model: spec.model.clone(), effort: spec.effort.clone(),
                        permission: spec.permission.clone(),
                        checks: (!spec.checks.is_empty()).then(|| spec.checks.iter().map(|c| c.run.clone()).collect()),
                        source: Some(format!("plan {}", prun.name)), ..Fields::default()
                    })
                })().with_context(refused)?;
                if let Some(account) = &spec.account { home::account(account, provider).with_context(refused)?; }
                tasks.push((spec, fields));
            }
            let mut created = BTreeMap::<String, u32>::new();
            for (spec, mut fields) in tasks {
                let after: Vec<u32> = spec.after.iter().filter_map(|k| created.get(k).copied()).collect();
                if !after.is_empty() { fields.after = Some(after); }
                let id = db.add_with_memory(Some(&spec.title), true, true, &fields, prun.memory)?;
                db.set_fact(id, "plan.run", &prun.digest)?;
                if prun.once { db.set_fact(id, "plan.file", &prun.plan)?; }
                if let (true, Some(d)) = (spec.may_open, spec.delegation) {
                    let room: u32 = db.conn().query_row("SELECT capacity FROM settings WHERE id=1", [], |r| r.get(0))?;
                    let limits = delegation::Limits { open: Some(d.open), total: Some(d.total), depth: Some(d.depth), running: Some(d.running.min(room)) };
                    if let Err(err) = db.delegate(id, &limits) { eprintln!("Note: the plan's limits for the tasks #{id} may open were not set: {err:#}"); }
                }
                point_out_task(&db.task(id)?);
                created.insert(spec.key.clone(), id);
            }
            emit(o.has("json"), &json!({ "plan": prun.name, "created": created, "waves": prun.waves }), || format!("Queued {} task(s) from plan {} (none started yet).", created.len(), prun.name))
        }
        "archive" => { user_only("archives a plan")?; let o = Opts::parse(rest, &[], &["json"])?; let arch = plans::archive_plan(&db.project, o.one("plans archive FILE")?)?; emit(o.has("json"), &arch, || format!("Archived {} -> {}", arch.from.display(), arch.to.display())) }
        "resolve-path" => { let o = Opts::parse(rest, &["worktree"], &[])?; println!("{}", plans::resolve_plan_write_path(&db.project, o.get("worktree").map(PathBuf::from).as_deref(), o.one("plans resolve-path PATH [--worktree DIR]")?)?.display()); Ok(()) }
        "plan-first" => { let name = Opts::parse(rest, &[], &[])?.rest.join(" "); ensure!(!name.trim().is_empty(), "Use plans plan-first NAME"); println!("{}", plans::plan_first_instructions(&name, &plans::plans_dir(&db.project))); Ok(()) }
        "dag" => {
            let o = Opts::parse(rest, &["slots", "var"], &["json"])?;
            let (file, slots) = (o.one("plans dag FILE [--slots N] [--json]")?, o.opt_u32("slots")?.unwrap_or(4));
            let prev = plans::preview(&db.project, file, &parse_vars(o.all("var"))?, &plans::load_checks(&db.project)?, vault::sha256_hex)?;
            let d = plans::schedule(&prev.specs).map_err(|e| anyhow!("{e}"))?;
            let waves = d.waves(slots as usize);
            emit(o.has("json"), &json!({ "order": d.order(), "waves": waves }), || waves.iter().enumerate().map(|(i, w)| format!("Wave {}: {}", i + 1, w.join(", "))).collect::<Vec<_>>().join("\n"))
        }
        other => bail!("Unknown plans subcommand {other:?}. Use list, preview, approve, run, archive, resolve-path, plan-first or dag"),
    }
}

fn cmd_helpers(db: &Board, args: &[OsString]) -> Result<u8> {
    let (sub, rest) = parse_sub(args, "helpers list|show NAME|replay NAME|regression [--dir DIR] [--json]")?;
    match sub {
        "list" => {
            let (o, items) = (Opts::parse(rest, &[], &["json"])?, activity::list_receipts(db.state_dir())?);
            emit(o.has("json"), &items, || if items.is_empty() { "No helper receipts yet.".to_owned() } else {
                items.iter().map(|r| format!("{} ({}, {}, {} {})", r.name, r.kind, r.outcome, r.provider, r.model)).collect::<Vec<_>>().join("\n")
            })?;
        }
        "show" => print_pretty(&activity::read_receipt(db.state_dir(), Opts::parse(rest, &[], &["json"])?.one("helpers show NAME")?)?)?,
        "replay" => { let res = activity::replay_receipt(db.state_dir(), Opts::parse(rest, &[], &["json"])?.one("helpers replay NAME")?)?; print_pretty(&res)?; if !res.valid { return Ok(1); } }
        "regression" => {
            let o = Opts::parse(rest, &["dir"], &["json"])?;
            let rep = activity::run_regression(&o.get("dir").map(PathBuf::from).unwrap_or_else(|| db.state_dir().join("helpers").join("regression")))?;
            print_pretty(&rep)?;
            if rep.failed > 0 { return Ok(1); }
        }
        other => bail!("Unknown helpers verb {other:?}. Use list, show, replay or regression"),
    }
    Ok(0)
}

fn cmd_addons(args: &[OsString]) -> Result<u8> {
    let usage = "Use addons describe | inspect | list | install DIR | link DIR | enable ID [--grant CAP]... [--all-boards | --board BOARD_ID] [--auto-start] [--keep RETENTION] | disable ID | start ID | stop ID | grants [ID] | status [ID] | revoke ID | purge-data ID | uninstall ID [--delete-data] | bus";
    let (sub, rest) = parse_sub(args, usage)?;
    match sub {
        "describe" if rest.is_empty() => print_pretty(&crate::addons::describe())?,
        "inspect" if rest.is_empty() => print_pretty(&crate::addons::inspect_manifest(io::stdin().lock())?)?,
        "list" if rest.is_empty() => print_pretty(&crate::addons::list()?)?,
        "install" => {
            let opts = Opts::parse(rest, &[], &[])?;
            let dir = opts.one(usage)?;
            print_pretty(&crate::addons::install(Path::new(dir))?)?;
        }
        "link" => {
            let opts = Opts::parse(rest, &[], &[])?;
            let dir = opts.one(usage)?;
            print_pretty(&crate::addons::link(Path::new(dir))?)?;
        }
        "enable" => {
            let opts = Opts::parse(rest, &["grant", "board", "keep"], &["all-boards", "auto-start"])?;
            let id = opts.one(usage)?;
            ensure!(
                !(opts.has("all-boards") && opts.given("board")),
                "Use --all-boards or --board BOARD_ID, not both"
            );
            let caps = opts.all("grant");
            let board_id = opts.get("board");
            let retention = opts.get("keep");
            print_pretty(&crate::addons::enable(
                id,
                &caps,
                opts.has("all-boards"),
                board_id.as_deref(),
                opts.has("auto-start"),
                retention.as_deref(),
            )?)?;
        }
        "disable" | "start" | "stop" | "revoke" | "purge-data" => {
            let opts = Opts::parse(rest, &[], &[])?;
            let id = opts.one(usage)?;
            let out = match sub {
                "disable" => crate::addons::disable(id)?,
                "start" => crate::addons::start(id)?,
                "stop" => crate::addons::stop(id)?,
                "revoke" => crate::addons::revoke(id)?,
                "purge-data" => crate::addons::purge_data(id)?,
                _ => unreachable!(),
            };
            print_pretty(&out)?;
        }
        "grants" | "status" => {
            let opts = Opts::parse(rest, &[], &[])?;
            ensure!(opts.rest.len() <= 1, "{usage}");
            let id = opts.rest.first().map(String::as_str);
            let out = if sub == "grants" {
                crate::addons::grants(id)?
            } else {
                crate::addons::status(id)?
            };
            print_pretty(&out)?;
        }
        "uninstall" => {
            let opts = Opts::parse(rest, &[], &["delete-data"])?;
            let id = opts.one(usage)?;
            print_pretty(&crate::addons::uninstall(id, opts.has("delete-data"))?)?;
        }
        "bus" if rest.is_empty() => {
            print_pretty(&crate::addons::serve_bus()?)?;
        }
        _ => bail!("{usage}"),
    }
    Ok(0)
}

fn cmd_measure(args: &[OsString], named: Option<PathBuf>) -> Result<u8> {
    use crate::measurement::{self, Grant, Provider};
    let usage = "Use measure describe | fields | status | start | pause | resume | stop | delete | export [--events] | tag ID TAG | verdict ID VERDICT";
    let (sub, rest) = parse_sub(args, usage)?;
    match sub {
        "describe" if rest.is_empty() => return print_pretty(&measurement::describe()).map(|()| 0),
        "fields" if rest.is_empty() => return print_pretty(&measurement::fields()?).map(|()| 0),
        _ => {}
    }
    user_only("measures sessions")?;
    match sub {
        "status" | "pause" | "resume" | "stop" | "delete" if rest.is_empty() => print_pretty(&measurement::manage(&project(named, false)?, sub)?)?,
        "export" => {
            let opts = Opts::parse_empty(rest, &[], &["events"], usage)?;
            let proj = project(named, false)?;
            if opts.has("events") { measurement::export_events(&proj, &mut io::stdout().lock())?; } else { print_pretty(&measurement::export(&proj)?)?; }
        }
        "start" => {
            let opts = Opts::parse_empty(rest, &["provider", "keep"], &["read-transcripts", "count-starts", "allow-unreviewed"], usage)?;
            let mut providers = Vec::new();
            for name in opts.all("provider") {
                let p = Provider::of(&name).with_context(|| format!("Unknown provider {name}"))?;
                if !providers.contains(&p) { providers.push(p); }
            }
            measurement::start(&project(named, false)?, Grant { providers, transcripts: opts.has("read-transcripts"), starts_counted: opts.has("count-starts"), unreviewed: opts.has("allow-unreviewed"), keep_days: opts.opt_num("keep", "Use --keep 7, 30 or 90")?.unwrap_or(0) })?;
        }
        "tag" | "verdict" => {
            let opts = Opts::parse(rest, &[], &[])?;
            let [id, word] = opts.rest.as_slice() else { bail!("{usage}") };
            measurement::note(&project(named, false)?, number(id)?, sub, word)?;
            println!("Recorded for #{id}");
        }
        _ => bail!("{usage}"),
    }
    Ok(0)
}

fn command() -> Result<u8> {
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut named = None;
    if args.first().is_some_and(|s| s == "--project") { ensure!(args.len() >= 2, "Missing project directory"); named = Some(PathBuf::from(&args[1])); args.drain(..2); }
    let Some((command, args)) = args.split_first() else { println!("{HELP}"); return Ok(0); };
    let cmd = command.to_str().context("Invalid command name")?;
    match cmd {
        "help" | "-h" | "--help" => { println!("{HELP}"); return Ok(0); }
        "--version" => { println!("entomatica {}", env!("CARGO_PKG_VERSION")); return Ok(0); }
        "fence" => return cmd_fence(args, named),
        "hook" => { cmd_hook(args, named)?; return Ok(0); }
        _ => {}
    }
    // Fail closed early on malformed/tampered ENTOMATICA_TASK for every other command.
    let _ = own_checked()?;
    match cmd {
        "account" => return cmd_account(args),
        "addons" => return cmd_addons(args),
        "boards" => { cmd_boards(args)?; return Ok(0); }
        "measure" => return cmd_measure(args, named),
        "models" => return cmd_models(args),
        "look" => { cmd_look(args)?; return Ok(0); }
        "setup" => {
            user_only("initializes a repository and board")?;
            let o = Opts::parse(args, &["remote"], &["no-board", "json"])?;
            let dir = o.rest.first().map(PathBuf::from).or(named).unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let r = setup::setup_workspace(&dir, o.get("remote").as_deref(), !o.has("no-board"))?;
            // As with init: the user made this board here, just now.
            if r.board_initialized { home::trust(&Board::open(&project(Some(dir), true)?)?)?; }
            emit(o.has("json"), &r, || format!("Workspace ready at {}", r.dir.display()))?;
            return Ok(0);
        }
        _ => {}
    }

    let proj = project(named, matches!(cmd, "init" | "import-entomatical"))?;
    match cmd {
        "import-entomatical" => { cmd_import(&proj, args)?; return Ok(0); }
        "doctor" => {
            let o = Opts::parse_empty(args, &[], &["json"], "doctor [--json]")?;
            let r = if proj.join(".entomatica").join("board.sqlite3").symlink_metadata().is_ok() {
                match Board::open_readonly(&proj) { Ok(mut db) => doctor::report(Some(&mut db), &proj)?, Err(err) => doctor::report_with_error(&proj, &format!("{err:#}"))? }
            } else { doctor::report(None, &proj)? };
            if o.has("json") { println!("{r}"); } else { doctor::print(&r); }
            return Ok(0);
        }
        "init" => {
            user_only("creates a board")?;
            let o = Opts::parse(args, &[], &[])?;
            ensure!(o.rest.len() <= 1, "Use init [LIMIT]");
            let limit = o.rest.first().map(|s| number(s)).transpose()?.unwrap_or(4);
            Board::init(&proj, limit)?;
            home::trust(&Board::open(&proj)?)?;
            println!("Created a board with {limit} slots. Queue a task with entomatica add \"Title\".");
            return Ok(0);
        }
        _ => {}
    }

    on_any_card(proj, cmd, args)
}

/// What a session may run on any card but its own, on any board that is the user's, as the user
/// would, and how the records of both cards call it. The card's number comes right after the command.
const ON_CARDS: [(&str, &str); 15] = [
    ("type", "Typed into"), ("stop", "Stopped"), ("edit", "Changed"), ("done", "Marked done"), ("requeue", "Requeued"),
    ("resolve", "Resolved"), ("close", "Closed"), ("delete", "Deleted"), ("continue", "Continued"), ("schedule", "Scheduled"),
    ("check", "Checked"), ("deliver", "Delivered"), ("finish", "Finished"), ("merge", "Merged"), ("discard", "Discarded"),
];

/// Runs a command for the user, or for a session that acts on its own card, on another one or on a
/// card of another board. Turned off with the preference ui.auto_delegate, on either board.
fn on_any_card(proj: PathBuf, cmd: &str, args: &[OsString]) -> Result<u8> {
    let Some(me) = own_checked()? else { return on_board(&proj, cmd, args) };
    let own = project(None, false).unwrap_or_else(|_| proj.clone());
    let (away, id) = (own != proj, args.first().and_then(|a| a.to_str()).and_then(|a| a.parse::<u32>().ok()));
    let verb = ON_CARDS.iter().find(|(c, _)| *c == cmd).map(|(_, v)| *v)
        .or_else(|| away.then_some(match cmd { "start" => "Started", "send" => "Left a message for", "add" => "Queued a card", _ => "" }).filter(|v| !v.is_empty()));
    if away && matches!(cmd, "receive" | "consult") { bail!("{cmd} works on this session's own board. Leave out --project"); }
    let Some(verb) = verb else { return on_board(&proj, cmd, args) };
    if cmd != "add" && (id.is_none() || (!away && id == Some(me))) { return on_board(&proj, cmd, args); }
    let mut db = Board::open(&proj)?;
    let mut mine = if away { Board::open(&own)? } else { Board::open(&proj)? };
    if !(delegation::auto_delegate_enabled(&db) && delegation::auto_delegate_enabled(&mine)) {
        ensure!(!away, "The user has turned off sessions acting on other cards (ui.auto_delegate). Nothing was changed");
        return on_board(&proj, cmd, args);
    }
    home::require(&db)?;
    let title = id.map(|id| db.task(id).map(|t| t.title)).transpose()?.unwrap_or_default();
    let (here, there) = (board_name(&own), board_name(&proj));
    let mut args = args.to_vec();
    match cmd {
        // Nobody sits at a session's terminal, so what it starts is held or opens in its panel.
        "start" => args.insert(1, "--detach".into()),
        "add" => away_permission(&mut mine, me, &mut args)?,
        "send" => {
            let o = Opts::parse(&args[1..], &["text", "text-file"], &[])?;
            let text = o.text("text")?.context("Use --text or --text-file")?;
            args = vec![args[0].clone(), "--text".into(), format!("From task #{me} on the {here} board ({}):\n{text}", own.display()).into()];
        }
        _ => {}
    }
    let code = { let _as_the_user = clear_task_env(); on_board(&proj, cmd, &args)? };
    let card = id.map(|id| format!(" #{id}")).unwrap_or_default();
    let (place, by) = if away { (format!(" on the {there} board"), format!("#{me} on the {here} board")) } else { (String::new(), format!("#{me}")) };
    mine.noted(me, Some(me), if away { me } else { id.unwrap_or(me) }, &format!("{verb}{card} \"{title}\"{place}").replace(" \"\"", ""))?;
    // A deleted card has no record left, and a new one has its own.
    if let Some(id) = id.filter(|_| cmd != "delete") { db.noted(id, (!away).then_some(me), id, &format!("{verb} by {by}"))?; }
    Ok(code)
}

fn board_name(project: &Path) -> String { project.file_name().map_or_else(|| project.display().to_string(), |n| n.to_string_lossy().into_owned()) }

/// A card that a session queues on another board has no wider permission than the session's own, as on its own board.
fn away_permission(mine: &mut Board, me: u32, args: &mut Vec<OsString>) -> Result<()> {
    ensure!(!args.iter().any(|a| a == "--start"), "Queue it first, then run  entomatica --project DIR start ID");
    let own = mine.task(me)?.permission;
    let asked = args.iter().enumerate().find_map(|(n, a)| {
        let a = a.to_str()?;
        if a == "--permission" { args.get(n + 1)?.to_str().map(str::to_owned) } else { a.strip_prefix("--permission=").map(str::to_owned) }
    });
    match asked {
        Some(p) => ensure!(!delegation::widens(&p, &own), "Only the user can give a task a wider permission than this session's own task has, which is {}", if own.is_empty() { "the provider's own default" } else { &own }),
        None if !own.is_empty() => args.splice(0..0, ["--permission".into(), own.into()]).for_each(drop),
        None => {}
    }
    Ok(())
}

/// Every board that is the user's on this computer, with its cards that are not done.
fn cmd_boards(args: &[OsString]) -> Result<()> {
    let o = Opts::parse_empty(args, &[], &["json"], "boards [--json]")?;
    let mut all = Vec::new();
    for (_, dir) in home::list_trusted_boards()? {
        let Ok(db) = Board::open_readonly(&dir) else { continue };
        let Ok(snap) = db.snapshot_readonly() else { continue };
        let open: Vec<Value> = snap.tasks.iter().filter(|t| t.state != "done")
            .map(|t| json!({ "id": t.id, "state": t.state, "attention": t.attention, "provider": t.provider, "title": t.title })).collect();
        all.push(json!({ "project": dir, "open": open }));
    }
    emit(o.has("json"), &all, || all.iter().map(|b| {
        let cards = b["open"].as_array().into_iter().flatten().map(|t| format!("\n  #{:<5} {:<12} {:<12} {}", t["id"], jstr(t, "state"), jstr(t, "provider"), view::clean(jstr(t, "title"))));
        format!("{}{}", jstr(b, "project"), cards.collect::<String>())
    }).collect::<Vec<_>>().join("\n"))
}

fn on_board(proj: &Path, cmd: &str, args: &[OsString]) -> Result<u8> {
    let has_flag_before_dd = |flags: &[&str]| {
        args.iter().take_while(|a| *a != "--").any(|a| {
            a.to_str().is_some_and(|s| flags.iter().any(|f| s == *f || s.strip_prefix(f).is_some_and(|r| r.starts_with('='))))
        })
    };
    let read_only = match cmd {
        "events" | "usage" | "status-line" | "processes" | "reference" => true,
        "errors" => !has_flag_before_dd(&["--clear"]),
        "pref" => !has_flag_before_dd(&["--value", "--value-file", "--clear"]),
        _ => false,
    };
    let mut db = if read_only { Board::open_readonly(proj)? } else { Board::open(proj)? };
    match cmd {
        "trust" => { ensure!(own_checked()?.is_none(), "Only the user can say a board is theirs"); home::trust(&db)?; println!("This board's tasks can now start their providers from this computer."); }
        "add" => return cmd_add(&mut db, args),
        "edit" => cmd_edit(&mut db, args)?,
        "title" => { user_only("asks a model for a task's title")?; let (o, id) = Opts::parse_id(args, &["provider", "account", "model", "effort"], &["pause"], "title ID [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]")?; return paused(o.has("pause"), helper::title(&mut db, id, &parse_ask(&o))); }
        "refine" => {
            user_only("asks a model to refine a draft")?;
            let o = Opts::parse(args, &["draft-file", "answers-file", "result-file", "provider", "account", "model", "effort"], &["pause"])?;
            let usage = "Use refine --draft-file F [--answers-file A] [--result-file R] [--provider claude|codex] [--account A] [--model M] [--effort E] [--pause]";
            ensure!(o.rest.is_empty(), "{usage}");
            return paused(o.has("pause"), refine::refine(&db, &refine::Given { draft: PathBuf::from(o.req("draft-file", usage)?), answers: o.get("answers-file").map(PathBuf::from), result: o.get("result-file").map(PathBuf::from), ask: parse_ask(&o) }));
        }
        "deliver" => return cmd_deliver(&mut db, args),
        "limit" => { user_only("changes the concurrency limit")?; let n = number(Opts::parse(args, &[], &[])?.one("limit N")?)?; db.set_limit(n)?; println!("Concurrency limit set to {n}. Existing sessions keep running."); }
        "list" => {
            let o = Opts::parse_empty(args, &[], &["json"], "list [--json]")?;
            let mut snap = if home::trusted(&db).unwrap_or(false) { db.snapshot()? } else { db.snapshot_readonly()? };
            if o.has("json") { history::fill(&db, &mut snap.tasks)?; println!("{}", serde_json::to_string(&snap)?); } else { view::show(&snap)?; }
        }
        "watch" => view::watch(&mut db)?,
        "follow" => { let o = Opts::parse_empty(args, &["events"], &[], "follow [--events N]")?; return follow::follow(&mut db, o.opt_num::<u32>("events", "Use follow [--events N]")?.unwrap_or(400)); }
        "pref" => cmd_pref(&db, args)?,
        "show" => cmd_show(&mut db, args)?,
        "search" => cmd_search(&db, args)?,
        "errors" => cmd_errors(&db, args)?,
        "events" => {
            let (o, mut out) = (Opts::parse(args, &["from", "ids", "limit"], &["json"])?, io::stdout().lock());
            if o.given("ids") {
                ensure!(o.rest.is_empty() && !o.given("from"), "Use events --ids A,B,C [--limit N] [--json]");
                let ids = o.opt_csv("ids").unwrap_or_default().iter().map(|s| target(s)).collect::<Result<Vec<_>>>()?;
                let mut grouped = db.events_for_tasks(&ids, o.opt_parse::<u32>("limit")?.unwrap_or(50))?;
                if o.has("json") {
                    let map: serde_json::Map<String, Value> = ids.into_iter().map(|id| Ok((id.to_string(), serde_json::to_value(grouped.remove(&id).unwrap_or_default())?))).collect::<Result<_>>()?;
                    writeln!(out, "{}", Value::Object(map))?;
                } else {
                    for id in ids { for e in grouped.remove(&id).unwrap_or_default() { writeln!(out, "{}", serde_json::to_string(&e)?)?; } }
                }
            } else {
                ensure!(o.rest.len() <= 1 && !o.given("limit") && !o.has("json"), "Use events [ID] [--from N]");
                for e in db.events(o.rest.first().map(|s| target(s)).transpose()?, o.opt_parse::<i64>("from")?.unwrap_or(0), 100_000)? { writeln!(out, "{}", serde_json::to_string(&e)?)?; }
            }
        }
        "wait" => {
            let o = Opts::parse_empty(args, &["ids", "after", "timeout"], &[], "wait [--ids A,B] [--after N] [--timeout S]")?;
            let ids = o.get("ids").map(|l| l.split(',').map(|s| target(s.trim())).collect::<Result<Vec<_>>>()).transpose()?.unwrap_or_default();
            return wait(&mut db, &ids, o.opt_parse::<i64>("after")?, o.opt_parse::<u64>("timeout")?.unwrap_or(600));
        }
        "run" => return cmd_run(&mut db, args),
        "start" => return cmd_start(&mut db, args),
        "consult" => return cmd_consult(&mut db, args),
        "__hold" => {
            user_only("starts a session holder directly")?; home::require(&db)?;
            let mut raw = Vec::new();
            io::stdin().lock().take((1 << 20) + 1).read_to_end(&mut raw)?;
            ensure!(raw.len() <= (1 << 20), "Start request exceeded 1 MiB limit");
            let line = String::from_utf8(raw).context("Start request must be UTF-8")?;
            let mut told = false;
            return hold::hold(&mut db, serde_json::from_str(line.lines().next().unwrap_or("")).context("Invalid start request")?, &mut |r| {
                if !std::mem::replace(&mut told, true) { if let Ok(t) = serde_json::to_string(&r) { println!("{t}"); let _ = io::stdout().flush(); } }
            });
        }
        "__plan" => {
            user_only("inspects a provider launch plan")?; home::require(&db)?;
            let task = db.task(Opts::parse_id(args, &[], &[], "__plan ID")?.1)?;
            println!("{}", if task.provider == "claude" { json!({ "settings": serde_json::from_str::<Value>(&fs::read_to_string(provider::claude_settings(&db, &task, false)?)?)? }) } else {
                let p = provider::plan(&db, &task, Shown::Held)?;
                json!({ "program": p.program, "args": p.args, "env": p.env.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>() })
            });
        }
        "__start-failed" => {
            user_only("records a failed session start")?; home::require(&db)?;
            let (o, id) = Opts::parse_id(args, &["exit"], &[], "__start-failed ID [--exit N]")?;
            let (exit, mut out) = (o.opt_num::<i32>("exit", "Use --exit N")?, Vec::new());
            io::stdin().lock().take(1 << 20).read_to_end(&mut out)?;
            if let Some(line) = session::start_failed(&db, id, &out, exit)? { println!("{line}"); }
        }
        "attach" => {
            user_only("watches and types into a session")?;
            let (o, id) = Opts::parse_id(args, &["history"], &["frames"], "attach ID [--frames [--history N]]")?;
            let h = o.opt_parse::<u32>("history")?;
            if o.has("frames") { return attach::frames(&db, id, h.unwrap_or(0)); }
            ensure!(h.is_none(), "--history goes with --frames");
            return attach::attach(&db, id);
        }
        "type" => {
            user_only("types into a session")?;
            let (o, id) = Opts::parse_id(args, &["text", "text-file", "key"], &["enter"], "type ID [--text T] [--key K] [--enter]")?;
            let (text, keys, enter) = (o.text("text")?.unwrap_or_default(), o.all("key"), o.has("enter"));
            let task = db.task(id)?;
            if db.in_claude_panel(&task)? {
                ensure!(!text.trim().is_empty() && keys.is_empty() && enter, "Task #{id} runs in Claude's panel, which takes a whole line and no keys. Use  entomatica type {id} --text T --enter");
                attach::type_in_panel(&mut db, id, &text)?;
            } else if task.place == "panel" && task.provider == "claude" {
                bail!("Task #{id} runs in Claude's panel without Entomatica's wrapper, so it takes no line from the board. Type in its panel to go on, or stop and resume it");
            } else { attach::type_in(&db, id, &text, &keys, enter)?; }
        }
        "processes" => { home::require(&db)?; let (o, id) = Opts::parse_id(args, &[], &["all", "json"], "processes ID [--all] [--json]")?; print!("{}", crate::procs::told(&db, id, o.has("all"), o.has("json"))?); }
        "agents" => {
            home::require(&db)?;
            let o = Opts::parse(args, &[], &["json"])?;
            let (id, agent) = match o.rest.as_slice() { [id] => (target(id)?, None), [id, a] => (target(id)?, Some(a.as_str())), _ => bail!("Use agents ID [AGENT] [--json]") };
            print!("{}", agents::told(&mut db, id, agent, o.has("json"))?);
        }
        "screen" => { let (o, id) = Opts::parse_id(args, &["lines"], &[], "screen ID [--lines N]")?; println!("{}", attach::screen(&db, id, o.opt_parse::<u16>("lines")?.unwrap_or(60))?); }
        "stop" => {
            home::require(&db)?;
            let (_, id) = Opts::parse_id(args, &[], &[], "stop ID")?;
            delegated_op(&mut db, id, "stops a session", "Stopped", "", |db| {
                if db.task(id)?.held { attach::stop(db, id)?; println!("#{id} is stopping"); } else {
                    println!("#{id} is stopping: {}", match db.ask_stop(id)? {
                        "settled" => "its session has stopped and moved to Review",
                        "antigravity" => "the editor window that has its conversation was asked to cancel it",
                        "codex" => "the process that runs its conversation in Codex's panel interrupts its turn, and the task moves to Review",
                        "grok" => "the process that runs its conversation in Grok's panel cancels its turn, and the task moves to Review",
                        "claude" => "the process that runs its conversation in Claude Code's panel ends it within a few seconds, and the panel shows the conversation as ended",
                        _ => "the command that runs it in its terminal ends its program within a few seconds",
                    });
                }
                horizon::observe_control_warn(db, id, "task_stopped");
                Ok(())
            })?;
        }
        "close" => { let (_, id) = Opts::parse_id(args, &[], &[], "close ID")?; delegated_op(&mut db, id, "closes a task", "Closed", ": its work was in already", |db| { println!("{}", finish::close(db, id)?); Ok(()) })?; }
        "delegate" => cmd_delegate(&mut db, args)?,
        "panel" => return cmd_panel(&mut db, args),
        "adopt" => cmd_adopt(&mut db, args)?,
        "send" => { let (o, id) = Opts::parse_id(args, &["text", "text-file"], &[], "send ID --text T")?; leave(&mut db, id, &o.text("text")?.context("Use --text or --text-file")?)?; }
        "reference" => { let o = Opts::parse(args, &[], &[])?; ensure!(matches!(o.rest.len(), 1 | 2), "Use reference ID [STAMP]"); print_pretty(&recall::reference(&mut db, target(&o.rest[0])?, o.rest.get(1).map(String::as_str))?)?; }
        "report" => cmd_report(&mut db, args)?,
        "prompts" => cmd_prompts(&mut db, args)?,
        "handoffs" => cmd_handoffs(&mut db, args)?,
        "handoff" => { let (_, id) = Opts::parse_id(args, &[], &[], "handoff ID")?; ensure!(db.task(id)?.attempt > 0, "Task #{id} has never run, so it has nothing to hand over"); let text = handoff::request(&db)?; leave(&mut db, id, &text)?; }
        "continue" => cmd_continue(&mut db, args)?,
        "receive" => {
            let o = Opts::parse(args, &[], &[])?;
            ensure!(o.rest.len() <= 1, "Use receive [ID]");
            let caller = own_checked()?;
            let id = match o.rest.first() { Some(s) => target(s)?, None => caller.context("Name a task, or run this inside a session")? };
            ensure!(caller.is_none_or(|c| c == id), "Reading marks messages as read, so a session reads only its own:  entomatica receive");
            println!("{}", Value::Array(db.receive(id, caller == Some(id))?.into_iter().map(|(id, from, at, text)| json!({ "id": id, "from": from, "at": at, "text": text })).collect()));
        }
        "done" | "requeue" | "resolve" => cmd_state_change(&mut db, cmd, args)?,
        "merge" | "discard" => cmd_merge_discard(&mut db, cmd == "merge", args)?,
        "finish" => return cmd_finish(&mut db, args),
        "conflicts" => {
            let o = Opts::parse_empty(args, &[], &["json"], "conflicts [--json]")?;
            let radar = conflicts::radar(&mut db)?;
            emit(o.has("json"), &radar, || if radar.tasks.is_empty() { format!("No open worktree branches to check against {}.", radar.onto) } else {
                let mut lines = vec![format!("Conflict radar against {}:", radar.onto)];
                lines.extend(radar.tasks.iter().map(|t| {
                    let main_note = if t.conflicts_with_main.is_empty() { "clean vs main".to_owned() } else { format!("CONFLICTS with {}: {}", radar.onto, t.conflicts_with_main.join(", ")) };
                    let pair_note = if t.conflicts_with.is_empty() { String::new() } else { format!(" | may conflict with {}", t.conflicts_with.iter().map(|p| format!("#{} ({})", p.id, p.files.join(", "))).collect::<Vec<_>>().join("; ")) };
                    format!("  #{}{}  {}{}", t.id, if t.dirty { " (dirty)" } else { "" }, main_note, pair_note)
                }));
                if !radar.clean_review.is_empty() { lines.push(format!("Clean in Review (finish order): {}", radar.clean_review.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", "))); }
                lines.join("\n")
            })?;
        }
        "prepare-resolve" => {
            user_only("prepares a task's worktree to resolve merge conflicts")?;
            let (o, id) = Opts::parse_id(args, &[], &["push", "json"], "prepare-resolve ID [--push] [--json]")?;
            let res = conflicts::prepare_resolve(&mut db, id, o.has("push"))?;
            if o.has("json") { println!("{}", serde_json::to_string(&res)?); }
            else {
                let target_name = res["target"].as_str().or_else(|| res["onto"].as_str()).unwrap_or("main");
                match jstr(&res, "status") {
                    "up_to_date" => println!("Task #{id} is already up to date with {target_name}."),
                    "clean" => println!("Merged {target_name} cleanly into #{id}; ready for Finish."),
                    "conflicts" => {
                        let files: Vec<&str> = res["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        println!("Prepared merge conflicts with {target_name} for #{id} in: {}", files.join(", "));
                    }
                    _ => println!("{res}"),
                }
            }
        }
        "finish-check" => {
            let (o, id) = Opts::parse_id(args, &["expect-ancestor"], &["push", "json"], "finish-check ID [--push] [--expect-ancestor SHA]... [--json]")?;
            let res = conflicts::finish_check(&mut db, id, o.has("push"), &o.all("expect-ancestor"))?;
            if o.has("json") { println!("{}", serde_json::to_string(&res)?); } else { println!("Task #{id}: {}", if res["ready_to_finish"].as_bool().unwrap_or(false) { "ready to finish" } else { "needs attention before finish" }); }
        }
        "sync-main" => {
            user_only("merges the project's branch into a clean task worktree")?;
            let (o, id) = Opts::parse_id(args, &[], &["json"], "sync-main ID [--json]")?;
            let res = conflicts::sync_main(&mut db, id)?;
            if o.has("json") { println!("{}", serde_json::to_string(&res)?); } else { println!("Task #{id}: {}", jstr(&res, "status")); }
        }
        "check" => return cmd_check(&mut db, args),
        "changes" => { let (o, id) = Opts::parse_id(args, &[], &["json"], "changes ID [--json]")?; let f = finish::changes(&mut db, id)?; if o.has("json") { println!("{f}"); } else { view::changes(&f)?; } }
        "delete" => cmd_delete(&mut db, args)?,
        "schedule" => return cmd_schedule(&mut db, args),
        "prune" => {
            user_only("removes done tasks from the board")?;
            let o = Opts::parse(args, &["days"], &["dry-run", "json"])?;
            let Some(days) = prune::days(o.get("days").as_deref(), db.pref(prune::PREF)?.as_deref())? else { println!("Done tasks are kept: give --days N or set  entomatica pref {} --value N", prune::PREF); return Ok(0); };
            let r = prune::run(&mut db, days, o.has("dry-run"), now_i64())?;
            emit(o.has("json"), &r.json(), || r.text())?;
        }
        "vault" => cmd_vault(&db, args)?,
        "context" => cmd_context(&db, args)?,
        "discover" => {
            let o = Opts::parse(args, &[], &["json", "include-inactive"])?;
            let mut tracked = if o.has("include-inactive") { db.active_owned_sessions()? } else { db.sessions()? };
            tracked.extend(db.active_in_flight_agy_sessions()?);
            let mut cfg = discover::DiscoverConfig::for_machine();
            cfg.own_pids.extend(db.active_owned_pids()?);
            let r = discover::discover_sessions(&db.project, &cfg, &tracked, &tombstones_pref(&db)?);
            if !o.has("json") { for w in &r.warnings { eprintln!("Warning: {w}"); } }
            emit(o.has("json"), &r, || if r.sessions.is_empty() { "No untracked provider sessions found in this folder.".to_owned() } else { r.sessions.iter().map(|s| format!("{:?}  {}  {}", s.provider, s.session_id, s.title.as_deref().unwrap_or(""))).collect::<Vec<_>>().join("\n") })?;
        }
        "dismiss" => { user_only("dismisses discovered sessions")?; let o = Opts::parse(args, &[], &[])?; let sid = o.one("dismiss SESSION_ID")?; let mut t = tombstones_pref(&db)?; t.dismiss(sid); db.set_pref("dismissed", &t.to_json_string()?)?; println!("Dismissed session {sid}."); }
        "pr" => { if args.first().and_then(|s| s.to_str()) == Some("create") { user_only("opens a pull request on the remote in the user's name")?; } return pr::run_pr(&db.project, args); }
        "issues" => match args.first().and_then(|s| s.to_str()) {
            Some(sub @ ("link" | "unlink")) => {
                user_only("links or unlinks GitHub issues")?;
                let id = target(args.get(1).and_then(|s| s.to_str()).with_context(|| format!("Usage: entomatica issues {sub} ID{}", if sub == "link" { " N" } else { "" }))?)?;
                db.task(id)?;
                if sub == "link" {
                    let n: u64 = args.get(2).and_then(|s| s.to_str()).map(|s| s.trim_start_matches('#')).and_then(|s| s.parse().ok()).filter(|&n| n > 0).context("Usage: entomatica issues link ID N")?;
                    db.set_fact(id, "issue", &n.to_string())?;
                    println!("Linked GitHub issue #{n} to task #{id}.");
                } else { db.set_fact(id, "issue", "")?; println!("Removed the GitHub issue link from task #{id}."); }
            }
            _ => return pr::run_issues(&db.project, args),
        },
        "review" => cmd_review(&mut db, args)?,
        "park" | "sweep" => cmd_park_sweep(&mut db, cmd == "park", args)?,
        "focus" | "rename" | "status-line" => return cmd_alias(&mut db, cmd, args),
        "usage" => {
            let o = Opts::parse(args, &["days"], &["json"])?;
            ensure!(o.rest_strs() == ["daily"], "Use usage daily [--days N] [--json]");
            let titles: Vec<(u32, String)> = db.conn().prepare_cached("SELECT id, title FROM tasks")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let title_map: HashMap<u32, &str> = titles.iter().map(|(id, t)| (*id, t.as_str())).collect();
            let daily = history::daily_with_titles(&db, &title_map, o.opt_u32("days")?.unwrap_or(14).min(366), now_u64())?;
            emit(o.has("json"), &daily, || history::table(&daily))?;
        }
        "chat" => cmd_chat(&mut db, args)?,
        "claim" | "claim-tree" | "transfer" | "request-takeover" | "approve" | "deny" => cmd_claim(&mut db, cmd, args)?,
        "subagent" => match args.first().and_then(|s| s.to_str()).unwrap_or_default() {
            "roles" => print_pretty(&subagent_hooks::load_roles(&db.project)?)?,
            "hooks" => {
                let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("entomatica"));
                let prefix = if cfg!(windows) {
                    format!("\"{}\" hook", exe.to_string_lossy())
                } else {
                    format!("{} hook", crate::util::text::posix_single_quote(&exe.to_string_lossy()))
                };
                print_pretty(&subagent_hooks::scoped_settings(&prefix))?;
            }
            sub @ ("brief" | "gate") => { let out = subagent_hooks::run_hook(if sub == "brief" { "subagent-brief" } else { "receipt-gate" }, &read_stdin_capped(4 << 20)?, &subagent_hooks::load_roles(&db.project)?, &[]); if !out.is_empty() { println!("{out}"); } }
            _ => bail!("Use subagent roles|hooks|brief|gate"),
        },
        "profiles" => cmd_profiles(&mut db, args)?,
        "plans" | "plan" => cmd_plans(&mut db, args)?,
        "helpers" => return cmd_helpers(&db, args),
        "horizon" | "ento-zon" => {
            let strings: Vec<String> = args.iter().map(|a| a.to_str().context("Arguments must be text").map(str::to_owned)).collect::<Result<_>>()?;
            if !strings.first().is_some_and(|s| HORIZON_READONLY.contains(&s.as_str())) { user_only("changes LongHoriZen settings or records")?; }
            if own_checked()?.is_some() {
                let mut it = strings[1..].iter();
                while let Some(arg) = it.next() {
                    if arg == "--prompt-file" { if let Some(p) = it.next() { check_session_file_read(p, "--prompt-file")?; } }
                    else if let Some(p) = arg.strip_prefix("--prompt-file=") { check_session_file_read(p, "--prompt-file")?; }
                }
            }
            return Ok(horizon::cli_horizon(&mut db, &strings)?.clamp(0, 255) as u8);
        }
        _ => bail!("Unknown command or arguments. Run entomatica --help for examples."),
    }
    Ok(0)
}

pub fn run() -> ExitCode {
    match command() {
        Ok(code) => ExitCode::from(code),
        Err(e) => { eprintln!("Entomatica: {e:#}"); ExitCode::FAILURE }
    }
}
