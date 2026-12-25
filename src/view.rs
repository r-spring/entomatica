use crate::board::{Board, Event, Snapshot, Task};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::thread;
use std::time::Duration;
mod desk;

fn interactive() -> bool {
    io::stdout().is_terminal() && env::var_os("TERM").is_none_or(|v| v != "dumb")
}

// What a person needs to know first: a running session that is waiting on them says so.
fn label(t: &Task) -> &str {
    match (t.state.as_str(), t.attention.as_str()) {
        ("running" | "starting", "asked") => "needs you",
        ("running" | "starting", "idle") => "turn ended",
        ("starting", _) if t.ticket => "opening",
        (state, _) => state,
    }
}

fn tag(name: &str, color: bool) -> String {
    let label = format!("{name:<12}");
    if !color {
        return label;
    }
    let code = match name {
        "running" | "starting" | "opening" => "1;96",
        "review" | "turn ended" => "1;92",
        "interrupted" | "failed" | "needs you" => "1;91",
        "queued" => "1;93",
        _ => "90",
    };
    format!("\x1b[{code}m{label}\x1b[0m")
}

pub(crate) fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

pub fn show(board: &Snapshot) -> Result<()> {
    let color = interactive() && env::var_os("NO_COLOR").is_none();
    let mut out = io::stdout().lock();
    let count = |state: &str| board.tasks.iter().filter(|t| t.state == state).count();
    let asking = board.tasks.iter().filter(|t| label(t) == "needs you").count();
    // A session that is open with its turn ended waits for a look as much as one that has closed.
    let review = board.tasks.iter().filter(|t| matches!(label(t), "review" | "turn ended")).count();
    write!(
        out,
        "Entomatica   {}/{} slots occupied   {} queued   {} to review",
        board.occupied,
        board.limit,
        count("queued"),
        review
    )?;
    if asking > 0 {
        write!(out, "   {asking} need you")?;
    }
    writeln!(out)?;
    if board.tasks.is_empty() {
        writeln!(
            out,
            "\nNo tasks yet. Try  entomatica add \"Review the next change\""
        )?;
        return Ok(());
    }
    writeln!(out, "\n    ID   STATE         PROCESS    FOLDER      OPENS IN   TASK")?;
    for t in &board.tasks {
        let label = tag(label(t), color);
        let pid = t.pid.map(|n| format!("{n}")).unwrap_or_default();
        let folder = if t.isolated { "worktree" } else { "project" };
        let title = clean(&t.title);
        let result = t
            .exit_code
            .filter(|n| *n != 0)
            .map(|n| format!("  (exit {n})"))
            .unwrap_or_default();
        let with = if t.provider.is_empty() {
            String::new()
        } else {
            format!("  [{}]", clean(&t.provider))
        };
        writeln!(
            out,
            "{:>6}   {label}  {pid:<10} {folder:<11} {:<10} {title}{with}{result}",
            t.id, t.place
        )?;
        if !t.line.is_empty() && matches!(t.state.as_str(), "running" | "starting") {
            writeln!(out, "{:>9}{}", "", clean(&t.line))?;
        }
        if let Some(said) = flag(t) {
            writeln!(out, "{:>9}{said}", "")?;
        }
        if t.state == "queued" && !t.ready {
            writeln!(out, "{:>9}Waits for {}", "", numbered(&t.needs))?;
        }
        if let Some(said) = scheduled(t) {
            writeln!(out, "{:>9}{said}", "")?;
        }
    }
    if count("interrupted") > 0 {
        writeln!(
            out,
            "\nAn owner disconnected. Check the process before using entomatica resolve ID."
        )?;
    }
    if count("queued") > 0 && board.occupied < board.limit as usize {
        writeln!(
            out,
            "\nIn another terminal   entomatica start next -- PROGRAM"
        )?;
    }
    Ok(())
}

// What the board has noticed about a session's manner, in words. It only ever says so: nothing
// is stopped, answered or restarted because of it.
pub fn flag(t: &Task) -> Option<String> {
    let said = match t.flag.as_str() {
        // A clock time and not a count: `watch` prints again only when the board changes.
        "quiet" => {
            let at = u64::try_from(t.updated).unwrap_or(0);
            let when = crate::history::when(at, now());
            return Some(if t.began.is_none() {
                format!("Quiet: no word since it started at {when}. It may be waiting at a question of its own: look at its terminal")
            } else {
                format!("Quiet: working, and nothing reported since {when}")
            });
        }
        "paused_repeating" => "Paused after identical consecutive tool calls",
        "limited" => "Stopped at a usage limit",
        "billing" => "Stopped on a billing or subscription problem. Waiting does not mend it: check the account with its provider",
        _ => return None,
    };
    Some(said.to_owned())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

// A start the user scheduled, in words: "starts after 14:00, after a reset of claude's own sign-in".
fn scheduled(t: &Task) -> Option<String> {
    let s = t.schedule.as_ref()?;
    let when = crate::history::when(s["at"].as_u64()?, now());
    let why = match s["how"].as_str() {
        Some("after-reset") => format!(", after a reset of {}", clean(s["called"].as_str().unwrap_or_default())),
        _ => String::new(),
    };
    let due = if s["due"] == true { "; its time has come, and an editor window starts it when a slot is free" } else { "" };
    Some(format!("starts after {when}{why}{due}"))
}

fn numbered(ids: &[u32]) -> String {
    ids.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ")
}

// A long text as a few short lines.
fn brief(text: &str, most: usize) -> Vec<String> {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = clean(&flat).chars().take(most).collect();
    if flat.chars().count() > most {
        cut.push('…');
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in cut.split(' ') {
        if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > 92 {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The files a task changed, for people.
pub fn changes(found: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    if found["isolated"] == true {
        let (branch, onto) = (word(&found["branch"]), word(&found["onto"]));
        if found["has_branch"] != true {
            writeln!(out, "Task #{} has no branch yet.", found["id"])?;
        } else {
            writeln!(
                out,
                "{branch} has {} commit(s) that {onto} has not, and lacks {} of its own.",
                found["ahead"], found["behind"]
            )?;
        }
        let files = list(&found["files"]);
        if !files.is_empty() {
            writeln!(out, "\n  On its branch ({})", found["total"])?;
        }
        for f in &files {
            let count = |v: &Value, sign: char| v.as_u64().map(|n| format!("{sign}{n}")).unwrap_or_default();
            writeln!(
                out,
                "    {:<2} {:>6} {:>6}  {}",
                word(&f["state"]),
                count(&f["added"], '+'),
                count(&f["removed"], '-'),
                clean(&word(&f["path"]))
            )?;
        }
    }
    let loose = list(&found["loose"]);
    if !loose.is_empty() {
        writeln!(out, "\n  Not committed ({})", loose.len())?;
        for f in &loose {
            writeln!(out, "    {:<2} {}", word(&f["state"]), clean(&word(&f["path"])))?;
        }
    } else if found["isolated"] != true {
        writeln!(out, "Nothing is uncommitted in the project folder, where task #{} works.", found["id"])?;
    }
    Ok(())
}

pub fn detail(t: &Task, events: &[Event], more: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "#{}  {}", t.id, clean(&t.title))?;
    writeln!(out, "  state       {}", label(t))?;
    writeln!(
        out,
        "  folder      {}",
        if t.isolated { "its own worktree" } else { "the project" }
    )?;
    writeln!(out, "  opens in    {}", t.place)?;
    for (name, value) in [
        ("provider", &t.provider),
        ("model", &t.model),
        ("effort", &t.effort),
        ("account", &t.account),
        ("permission", &t.permission),
        ("ultracode", &t.ultracode),
        ("session", &t.session),
        ("doing", &t.line),
    ] {
        if !value.is_empty() {
            writeln!(out, "  {name:<11} {}", clean(value))?;
        }
    }
    if t.goal_mode || t.swarm_mode {
        let mut modes = Vec::new();
        if t.goal_mode {
            modes.push("goal");
        }
        if t.swarm_mode {
            modes.push("swarm");
        }
        writeln!(out, "  modes       {}", modes.join(", "))?;
    }
    if let Some(orch) = t.agy_orchestrator.as_ref().and_then(Value::as_object) {
        let mut parts = Vec::new();
        let planner = orch.get("planner").and_then(Value::as_str).unwrap_or("");
        let planner_effort = orch.get("plannerEffort").and_then(Value::as_str).unwrap_or("");
        if !planner.is_empty() || !planner_effort.is_empty() {
            let p = [if planner.is_empty() { "default" } else { planner }, planner_effort]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(format!("planner: {p}"));
        }
        let executor = orch.get("executor").and_then(Value::as_str).unwrap_or("");
        let executor_effort = orch.get("executorEffort").and_then(Value::as_str).unwrap_or("");
        if !executor.is_empty() || !executor_effort.is_empty() {
            let e = [if executor.is_empty() { "default" } else { executor }, executor_effort]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(format!("executor: {e}"));
        }
        if !parts.is_empty() {
            writeln!(out, "  orchestrator {}", clean(&parts.join(" · ")))?;
        }
    }
    // A turn that ended with work still running, kept in Running. The label is not "held", which
    // `opens in` says of a session in a held terminal.
    if let Some(b) = &t.background {
        let output = match b["output"].as_u64() {
            Some(at) => format!("; output last written {}", crate::cli::ago(at)),
            None => String::new(),
        };
        writeln!(
            out,
            "  background  its turn ended {} with work still running{output}. It goes to Review when that work ends. A command holds it for 30 min after its last output and for 60 min after the turn ended at most, a sub-agent for 15 min after its last word",
            b["since"].as_u64().map(crate::cli::ago).unwrap_or_default()
        )?;
    }
    if let Some(place) = more["runs_in"].as_str() {
        writeln!(out, "  runs in     {}", clean(place))?;
    }
    if let Some(mode) = more["panel_mode"].as_str() {
        writeln!(out, "  mode        {}", clean(mode))?;
    }
    // The id the last start handed the provider, where the task names a model in short.
    let ran = &more["ran"];
    if let Some(id) = ran["id"].as_str().filter(|id| ran["name"] == t.model.as_str() && *id != t.model) {
        writeln!(out, "  started as  {}", clean(id))?;
    }
    if let Some(note) = ran["note"].as_str().filter(|_| ran["name"] == t.model.as_str()) {
        writeln!(out, "  noticed     {}", clean(note))?;
    }
    // What its sign-in was last seen to do, said of a task that could be started again.
    let seen = &more["sign_in_limit"];
    if let (Some(text), Some(at)) = (seen["text"].as_str(), seen["at"].as_u64()) {
        writeln!(out, "  sign-in     seen at a limit {}: {}", crate::cli::ago(at), clean(text))?;
    }
    if let Some(parent) = t.parent {
        writeln!(out, "  parent      #{parent}")?;
    }
    if let Some(grant) = &t.delegation {
        let n = |key: &str| grant[key].as_u64().unwrap_or(0);
        let used = |key: &str| grant["used"][key].as_u64().unwrap_or(0);
        writeln!(
            out,
            "  delegates   {} of {} open, {} of {} opened in all, {} of {} running, {} of {} levels deep",
            used("open"),
            n("open"),
            used("total"),
            n("total"),
            used("running"),
            n("running"),
            used("depth"),
            n("depth"),
        )?;
    }
    if let (Some(by), Some(under)) = (t.opened_by, t.delegated_under) {
        writeln!(out, "  opened by   #{by}, under #{under}'s delegation")?;
    }
    if let Some(pid) = t.pid {
        writeln!(out, "  process     {pid}")?;
    }
    writeln!(out, "  attempts    {}", t.attempt)?;
    if let Some(said) = scheduled(t) {
        writeln!(out, "  schedule    {said}")?;
    }
    if let Some((line, note)) = t.usage.as_ref().and_then(crate::history::said) {
        writeln!(out, "  usage       {line}")?;
        writeln!(out, "              {note}")?;
    }
    if !t.needs.is_empty() {
        writeln!(
            out,
            "  waits for   {}{}",
            numbered(&t.needs),
            if t.ready { "  (all done)" } else { "" }
        )?;
    }
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let checks = list(&more["checks"]);
    if !checks.is_empty() {
        let went = match t.checks.as_str() {
            "passed" => "passed",
            "failed" => "failed",
            _ => "not run since they were set or the work changed",
        };
        // The commit the last run tested, while that run still stands.
        let on = match more["results"]["rev"].as_str().filter(|_| !t.checks.is_empty()) {
            Some(rev) if more["results"]["uncommitted"] == true => format!(" on {}, with work not committed", clean(rev)),
            Some(rev) => format!(" on {}", clean(rev)),
            None => String::new(),
        };
        writeln!(out, "  checks      {went}{on}")?;
        for check in &checks {
            writeln!(out, "                {}", clean(check.as_str().unwrap_or_default()))?;
        }
    }
    if let Some(said) = flag(t) {
        writeln!(out, "  noticed     {said}")?;
    }
    // A session that ended its turn with some of its own list still open may have stopped early.
    let ended = matches!((t.state.as_str(), t.attention.as_str()), ("review", _) | (_, "idle" | "asked" | "background"));
    if ended && t.open_todos > 0 {
        writeln!(
            out,
            "  noticed     Ended its turn with {} of its own to-dos still open",
            t.open_todos
        )?;
    }
    if let Some(text) = more["finish"]["text"].as_str().filter(|_| more["finish"]["ok"] == false) {
        writeln!(out, "\n  The last Finish")?;
        for line in text.lines() {
            writeln!(out, "    {}", clean(line))?;
        }
    }
    if !t.prompt.trim().is_empty() {
        writeln!(out, "\n  Prompt")?;
        for line in t.prompt.trim().lines().take(12) {
            writeln!(out, "    {}", clean(line))?;
        }
        if t.prompt.trim().lines().count() > 12 {
            writeln!(out, "    …")?;
        }
    }
    let turns = list(&more["turns"]);
    if !turns.is_empty() {
        writeln!(out, "\n  Prompts and answers")?;
        for turn in turns.iter().rev().take(8).rev() {
            let text = |key: &str| turn[key].as_str().unwrap_or_default().to_owned();
            for (n, line) in brief(&text("prompt"), 300).iter().enumerate() {
                writeln!(out, "    {} {line}", if n == 0 { ">" } else { " " })?;
            }
            // The first 600 characters of the answer that ended the turn.
            for line in brief(&text("reply"), 600) {
                writeln!(out, "        {line}")?;
            }
        }
    }
    if let Some(seen) = more["activity"].as_object() {
        writeln!(out, "\n  Activity")?;
        if let Some(tools) = seen.get("tools").and_then(Value::as_object) {
            let mut used: Vec<(&String, u64)> =
                tools.iter().map(|(name, n)| (name, n.as_u64().unwrap_or(0))).collect();
            used.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let shown: Vec<String> = used.iter().take(10).map(|(name, n)| format!("{} {n}", clean(name))).collect();
            let failed = seen.get("failed").and_then(Value::as_u64).unwrap_or(0);
            writeln!(
                out,
                "    tools     {}{}",
                shown.join(", "),
                if failed > 0 { format!("  ({failed} failed)") } else { String::new() }
            )?;
        }
        let count = |key: &str| seen.get(key).and_then(Value::as_u64).unwrap_or(0);
        if count("agents") > 0 {
            writeln!(out, "    agents    {} started, {} ended", count("agents"), count("agentsEnded"))?;
        }
        let files = seen.get("files").map(list).unwrap_or_default();
        if !files.is_empty() {
            writeln!(out, "    wrote     {} file(s), most recent first", files.len())?;
            for file in files.iter().take(8) {
                writeln!(out, "                {}", clean(file.as_str().unwrap_or_default()))?;
            }
        }
    }
    let steps = list(&more["timeline"]);
    if !steps.is_empty() {
        writeln!(out, "\n  Timeline")?;
        for step in steps.iter().rev().take(20).rev() {
            writeln!(
                out,
                "    {}  {}",
                step["time"].as_str().unwrap_or_default(),
                clean(step["text"].as_str().unwrap_or_default())
            )?;
        }
    }
    // Who did what under a grant of delegation: the whole record, which the timeline may have
    // pushed out.
    let acts = list(&more["delegation_log"]);
    if !acts.is_empty() {
        writeln!(out, "\n  Delegation")?;
        for act in acts.iter().rev().take(40).rev() {
            let at = act["at"].as_u64().map(crate::cli::ago).unwrap_or_default();
            writeln!(out, "    {at:<11} {}", clean(act["text"].as_str().unwrap_or_default()))?;
        }
    }
    let todos = list(&more["todos"]);
    if !todos.is_empty() {
        writeln!(out, "\n  Its own list")?;
        for todo in &todos {
            let mark = match todo["status"].as_str() {
                Some("completed") => "x",
                Some("in_progress") => ">",
                _ => " ",
            };
            writeln!(out, "    [{mark}] {}", clean(todo["content"].as_str().unwrap_or_default()))?;
        }
    }
    if let Some(ran) = more["results"]["ran"].as_array() {
        for check in ran.iter().filter(|check| check["ok"] == false) {
            writeln!(out, "\n  Failed check: {}", clean(check["command"].as_str().unwrap_or_default()))?;
            for line in check["tail"].as_str().unwrap_or_default().lines() {
                writeln!(out, "    {}", clean(line))?;
            }
        }
    }
    if !events.is_empty() {
        writeln!(out, "\n  Latest events")?;
        for e in events {
            let data: String = clean(&e.data).chars().take(100).collect();
            writeln!(out, "    {:>6}  {:<10} {data}", e.id, e.kind)?;
        }
    }
    Ok(())
}

pub fn watch(db: &mut Board) -> Result<()> {
    ensure!(
        io::stdout().is_terminal(),
        "Use list --json for a machine-readable snapshot"
    );
    if interactive() && io::stdin().is_terminal() {
        return desk::open(db);
    }
    let mut last = None;
    let mut seen = None;
    let mut looked = std::time::Instant::now();
    loop {
        let version = db.data_version().ok();
        if last.is_none() || version != seen || looked.elapsed() >= Duration::from_secs(2) {
            seen = version;
            looked = std::time::Instant::now();
            let board = db.snapshot()?;
            if last.as_ref() != Some(&board) {
                if interactive() {
                    print!("\x1b[2J\x1b[H");
                }
                show(&board)?;
                println!("\nCtrl+C closes this board. Run watch again to reconnect.");
                io::stdout().flush()?;
                last = Some(board);
            }
        }
        thread::sleep(Duration::from_millis(750));
    }
}
