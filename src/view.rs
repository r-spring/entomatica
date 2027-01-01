use crate::board::{Board, Event, Snapshot, Task};
use crate::util::{text, time};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::io::{self, IsTerminal, Write};
use std::{env, thread, time::Duration};
mod desk;

fn interactive() -> bool { io::stdout().is_terminal() && env::var_os("TERM").is_none_or(|v| v != "dumb") }

fn label(t: &Task) -> &str {
    match (t.state.as_str(), t.attention.as_str(), t.running_via) {
        (_, _, Some("agents")) if t.group == "running" => "subagents",
        (_, _, Some("subcards")) if t.group == "running" => "subtasks",
        (_, _, Some("parent")) if t.group == "running" => "parent runs",
        ("running" | "starting", "asked", _) => "needs you",
        ("running" | "starting", "idle", _) => "turn ended",
        ("starting", _, _) if t.ticket => "opening",
        (state, _, _) => state,
    }
}

fn tag(name: &str, color: bool) -> String {
    let padded = format!("{name:<12}");
    if !color { return padded; }
    let code = match name {
        "running" | "starting" | "opening" | "subagents" | "subtasks" | "parent runs" => "1;96",
        "review" | "turn ended" => "1;92",
        "interrupted" | "failed" | "needs you" => "1;91",
        "queued" => "1;93",
        _ => "90",
    };
    format!("\x1b[{code}m{padded}\x1b[0m")
}

fn is_bidi(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn clean(s: &str) -> String { s.chars().filter(|&c| !c.is_control() && !is_bidi(c)).collect() }

pub fn show(board: &Snapshot) -> Result<()> {
    let color = interactive() && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let mut out = io::stdout().lock();
    let count = |st: &str| board.tasks.iter().filter(|t| t.state == st).count();
    let asking = board.tasks.iter().filter(|t| label(t) == "needs you").count();
    let review = board.tasks.iter().filter(|t| t.group == "review").count();
    write!(out, "Entomatica   {}/{} slots occupied   {} queued   {} to review", board.occupied, board.limit, count("queued"), review)?;
    if asking > 0 { write!(out, "   {asking} need you")?; }
    writeln!(out)?;
    if board.tasks.is_empty() {
        writeln!(out, "\nNo tasks yet. Try  entomatica add \"Review the next change\"")?;
        return Ok(());
    }
    writeln!(out, "\n    ID   STATE         PROCESS    FOLDER      OPENS IN   TASK")?;
    for t in &board.tasks {
        let pid = t.pid.map(|n| n.to_string()).unwrap_or_default();
        let folder = if t.isolated { "worktree" } else { "project" };
        let res = match (&t.exit_signal, t.exit_code) {
            (Some(sig), _) => format!("  (killed: {sig})"),
            (None, Some(n)) if n != 0 => format!("  (exit {n})"),
            _ => String::new(),
        };
        let with = if t.provider.is_empty() { String::new() } else { format!("  [{}]", clean(&t.provider)) };
        writeln!(out, "{:>6}   {}  {pid:<10} {folder:<11} {:<10} {}{with}{res}", t.id, tag(label(t), color), t.place, clean(&t.title))?;
        for sub in [
            (!t.line.is_empty() && matches!(t.state.as_str(), "running" | "starting")).then(|| clean(&t.line)),
            swarm_line(t),
            flag(t),
            (t.state == "queued" && !t.ready).then(|| format!("Waits for {}", numbered(&t.needs))),
            scheduled(t),
        ].into_iter().flatten() {
            writeln!(out, "{:>9}{sub}", "")?;
        }
    }
    if count("interrupted") > 0 { writeln!(out, "\nAn owner disconnected. Check the process before using entomatica resolve ID.")?; }
    if count("queued") > 0 && board.occupied < board.limit as usize { writeln!(out, "\nIn another terminal   entomatica start next -- PROGRAM")?; }
    Ok(())
}

pub(crate) fn swarm_compact_tag(t: &Task) -> Option<String> {
    let sw = t.swarm.as_ref()?;
    if sw.remote {
        return Some("swarm:remote".to_owned());
    }
    let mut parts = Vec::new();
    if sw.working > 0 { parts.push(format!("{}w", sw.working)); }
    if sw.waiting > 0 { parts.push(format!("{}p", sw.waiting)); }
    if sw.done > 0 { parts.push(format!("{}d", sw.done)); }
    if sw.attention > 0 { parts.push(format!("{}!", sw.attention)); }
    if parts.is_empty() {
        Some(format!("swarm:{}", sw.state))
    } else {
        Some(format!("swarm:{} {}", sw.state, parts.join("/")))
    }
}

pub(crate) fn swarm_line(t: &Task) -> Option<String> {
    let sw = t.swarm.as_ref()?;
    if sw.remote {
        return Some("Swarm (remote)".to_owned());
    }
    let mut parts = Vec::new();
    if sw.working > 0 { parts.push(format!("{} working", sw.working)); }
    if sw.waiting > 0 { parts.push(format!("{} waiting", sw.waiting)); }
    if sw.done > 0 { parts.push(format!("{} done", sw.done)); }
    if sw.killed > 0 { parts.push(format!("{} killed", sw.killed)); }
    if sw.attention > 0 { parts.push(format!("{} attention", sw.attention)); }
    if parts.is_empty() && sw.workers > 0 {
        parts.push(format!("{} worker{}", sw.workers, if sw.workers == 1 { "" } else { "s" }));
    }
    if sw.posts > 0 {
        parts.push(format!("{} post{}", sw.posts, if sw.posts == 1 { "" } else { "s" }));
    }
    let head = if parts.is_empty() {
        format!("Swarm [{}]", clean(&sw.state))
    } else {
        format!("Swarm [{}]: {}", clean(&sw.state), parts.join(", "))
    };
    let tail = sw.latest.as_ref().map(|p| {
        let preview = text::truncate_chars(&clean(&p.text), 72, "…");
        format!(" — #{} {}: {preview}", p.seq, clean(&p.agent))
    }).unwrap_or_default();
    Some(format!("{head}{tail}"))
}

pub fn flag(t: &Task) -> Option<String> {
    Some(match t.flag.as_str() {
        "quiet" => {
            let when = crate::history::when(u64::try_from(t.updated).unwrap_or(0), time::now_u64());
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
    }.to_owned())
}

fn scheduled(t: &Task) -> Option<String> {
    let s = t.schedule.as_ref()?;
    let when = crate::history::when(s["at"].as_u64()?, time::now_u64());
    let why = if s["how"].as_str() == Some("after-reset") {
        format!(", after a reset of {}", clean(s["called"].as_str().unwrap_or_default()))
    } else { String::new() };
    let due = if s["due"] == true { "; its time has come, and an editor window starts it when a slot is free" } else { "" };
    Some(format!("starts after {when}{why}{due}"))
}

fn numbered(ids: &[u32]) -> String { ids.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ") }
fn arr(v: &Value) -> &[Value] { v.as_array().map_or(&[], Vec::as_slice) }

fn brief(s: &str, most: usize) -> Vec<String> {
    let flat = clean(&s.split_whitespace().collect::<Vec<_>>().join(" "));
    let (mut lines, mut line) = (Vec::new(), String::new());
    for word in text::truncate_chars(&flat, most, "…").split(' ') {
        if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > 92 { lines.push(std::mem::take(&mut line)); }
        if !line.is_empty() { line.push(' '); }
        line.push_str(word);
    }
    if !line.is_empty() { lines.push(line); }
    lines
}

fn section(out: &mut impl Write, heading: &str, rows: &[String]) -> Result<()> {
    if !rows.is_empty() {
        writeln!(out, "\n  {heading}")?;
        for r in rows { writeln!(out, "    {r}")?; }
    }
    Ok(())
}

pub fn changes(found: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    fn s(v: &Value) -> &str { v.as_str().unwrap_or_default() }
    if found["isolated"] == true {
        let (branch, onto) = (s(&found["branch"]), s(&found["onto"]));
        if found["has_branch"] != true { writeln!(out, "Task #{} has no branch yet.", found["id"])?; }
        else { writeln!(out, "{branch} has {} commit(s) that {onto} has not, and lacks {} of its own.", found["ahead"], found["behind"])?; }
        let files = arr(&found["files"]);
        if !files.is_empty() { writeln!(out, "\n  On its branch ({})", found["total"])?; }
        for f in files {
            let cnt = |v: &Value, ch: char| v.as_u64().map(|n| format!("{ch}{n}")).unwrap_or_default();
            writeln!(out, "    {:<2} {:>6} {:>6}  {}", s(&f["state"]), cnt(&f["added"], '+'), cnt(&f["removed"], '-'), clean(s(&f["path"])))?;
        }
    }
    let loose = arr(&found["loose"]);
    if !loose.is_empty() {
        writeln!(out, "\n  Not committed ({})", loose.len())?;
        for f in loose { writeln!(out, "    {:<2} {}", s(&f["state"]), clean(s(&f["path"])))?; }
    } else if found["isolated"] != true {
        writeln!(out, "Nothing is uncommitted in the project folder, where task #{} works.", found["id"])?;
    }
    Ok(())
}

pub fn detail(t: &Task, events: &[Event], more: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "#{}  {}", t.id, clean(&t.title))?;
    let ran = &more["ran"];
    let ended = matches!((t.state.as_str(), t.attention.as_str()), ("review", _) | (_, "idle" | "asked" | "background"));
    let mut fields: Vec<(&str, String)> = vec![
        ("state", label(t).into()),
        ("folder", if t.isolated { "its own worktree" } else { "the project" }.into()),
        ("opens in", t.place.clone()),
    ];
    for (k, v) in [("provider", &t.provider), ("model", &t.model), ("effort", &t.effort), ("account", &t.account), ("permission", &t.permission), ("ultracode", &t.ultracode), ("session", &t.session), ("doing", &t.line)] {
        if !v.is_empty() { fields.push((k, clean(v))); }
    }
    let modes: Vec<&str> = [(t.goal_mode, "goal"), (t.swarm_mode, "swarm")].into_iter().filter(|(on, _)| *on).map(|(_, s)| s).collect();
    if !modes.is_empty() { fields.push(("modes", modes.join(", "))); }
    if let Some(orch) = t.agy_orchestrator.as_ref().and_then(Value::as_object) {
        let parts: Vec<String> = [("planner", "plannerEffort"), ("executor", "executorEffort")].into_iter().filter_map(|(mk, ek)| {
            let (m, e) = (orch.get(mk).and_then(Value::as_str).unwrap_or(""), orch.get(ek).and_then(Value::as_str).unwrap_or(""));
            (!m.is_empty() || !e.is_empty()).then(|| {
                let val = [if m.is_empty() { "default" } else { m }, e].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                format!("{mk}: {val}")
            })
        }).collect();
        if !parts.is_empty() { fields.push(("orchestrator", clean(&parts.join(" · ")))); }
    }
    for opt in [
        t.running_via.map(|via| {
            ("running via", match via {
                "agents" => "active subagents or swarm workers",
                "subcards" => "active subtasks",
                "parent" => "active parent task",
                _ => via,
            }.to_owned())
        }),
        swarm_line(t).map(|s| ("swarm", s)),
        t.background.as_ref().map(|b| {
            let o = b["output"].as_u64().map(|at| format!("; output last written {}", crate::cli::ago(at))).unwrap_or_default();
            ("background", format!("its turn ended {} with work still running{o}. It goes to Review when that work ends. A command holds it for 30 min after its last output and for 60 min after the turn ended at most, a sub-agent for 15 min after its last word", b["since"].as_u64().map(crate::cli::ago).unwrap_or_default()))
        }),
        more["runs_in"].as_str().map(|v| ("runs in", clean(v))),
        more["panel_mode"].as_str().map(|v| ("mode", clean(v))),
        ran["id"].as_str().filter(|id| ran["name"] == t.model.as_str() && *id != t.model).map(|id| ("started as", clean(id))),
        ran["note"].as_str().filter(|_| ran["name"] == t.model.as_str()).map(|n| ("noticed", clean(n))),
        more["sign_in_limit"]["text"].as_str().zip(more["sign_in_limit"]["at"].as_u64()).map(|(txt, at)| ("sign-in", format!("seen at a limit {}: {}", crate::cli::ago(at), clean(txt)))),
        t.parent.map(|p| ("parent", format!("#{p}"))),
        t.delegation.as_ref().map(|g| {
            let (n, u) = (|k: &str| g[k].as_u64().unwrap_or(0), |k: &str| g["used"][k].as_u64().unwrap_or(0));
            ("delegates", format!("{} of {} open, {} of {} opened in all, {} of {} running, {} of {} levels deep", u("open"), n("open"), u("total"), n("total"), u("running"), n("running"), u("depth"), n("depth")))
        }),
        t.opened_by.zip(t.delegated_under).map(|(by, under)| ("opened by", format!("#{by}, under #{under}'s delegation"))),
        t.pid.map(|p| ("process", p.to_string())),
        Some(("attempts", t.attempt.to_string())),
        scheduled(t).map(|s| ("schedule", s)),
        t.usage.as_ref().and_then(crate::history::said).map(|(l, n)| ("usage", format!("{l}\n              {n}"))),
        (!t.needs.is_empty()).then(|| ("waits for", format!("{}{}", numbered(&t.needs), if t.ready { "  (all done)" } else { "" }))),
    ].into_iter().flatten() { fields.push(opt); }
    for (k, v) in fields { writeln!(out, "  {k:<11} {v}")?; }
    let checks = arr(&more["checks"]);
    if !checks.is_empty() {
        let went = match t.checks.as_str() { "passed" => "passed", "failed" => "failed", _ => "not run since they were set or the work changed" };
        let on = match more["results"]["rev"].as_str().filter(|_| !t.checks.is_empty()) {
            Some(rev) if more["results"]["uncommitted"] == true => format!(" on {}, with work not committed", clean(rev)),
            Some(rev) => format!(" on {}", clean(rev)),
            None => String::new(),
        };
        writeln!(out, "  checks      {went}{on}")?;
        for c in checks { writeln!(out, "                {}", clean(c.as_str().unwrap_or_default()))?; }
    }
    if let Some(said) = flag(t) { writeln!(out, "  noticed     {said}")?; }
    if ended && t.open_todos > 0 { writeln!(out, "  noticed     Ended its turn with {} of its own to-dos still open", t.open_todos)?; }
    if let Some(txt) = more["finish"]["text"].as_str().filter(|_| more["finish"]["ok"] == false) {
        section(&mut out, "The last Finish", &txt.lines().map(clean).collect::<Vec<_>>())?;
    }
    if !t.prompt.trim().is_empty() {
        let mut pl: Vec<String> = t.prompt.trim().lines().take(12).map(clean).collect();
        if t.prompt.trim().lines().count() > 12 { pl.push("…".into()); }
        section(&mut out, "Prompt", &pl)?;
    }
    let turn_rows: Vec<String> = arr(&more["turns"]).iter().rev().take(8).rev().flat_map(|turn| {
        brief(turn["prompt"].as_str().unwrap_or_default(), 300).into_iter().enumerate().map(|(n, l)| format!("{} {l}", if n == 0 { ">" } else { " " }))
            .chain(brief(turn["reply"].as_str().unwrap_or_default(), 600).into_iter().map(|l| format!("    {l}")))
    }).collect();
    section(&mut out, "Prompts and answers", &turn_rows)?;
    if let Some(seen) = more["activity"].as_object() {
        writeln!(out, "\n  Activity")?;
        if let Some(tools) = seen.get("tools").and_then(Value::as_object) {
            let mut used: Vec<(&String, u64)> = tools.iter().map(|(k, n)| (k, n.as_u64().unwrap_or(0))).collect();
            used.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let shown: Vec<String> = used.iter().take(10).map(|(k, n)| format!("{} {n}", clean(k))).collect();
            let failed = seen.get("failed").and_then(Value::as_u64).unwrap_or(0);
            writeln!(out, "    tools     {}{}", shown.join(", "), if failed > 0 { format!("  ({failed} failed)") } else { String::new() })?;
        }
        let cnt = |k: &str| seen.get(k).and_then(Value::as_u64).unwrap_or(0);
        if cnt("agents") > 0 { writeln!(out, "    agents    {} started, {} ended", cnt("agents"), cnt("agentsEnded"))?; }
        let files = seen.get("files").map(arr).unwrap_or_default();
        if !files.is_empty() {
            writeln!(out, "    wrote     {} file(s), most recent first", files.len())?;
            for f in files.iter().take(8) { writeln!(out, "                {}", clean(f.as_str().unwrap_or_default()))?; }
        }
    }
    section(&mut out, "Timeline", &arr(&more["timeline"]).iter().rev().take(20).rev()
        .map(|s| format!("{}  {}", s["time"].as_str().unwrap_or_default(), clean(s["text"].as_str().unwrap_or_default()))).collect::<Vec<_>>())?;
    if let Some(sw) = more["swarm"].as_object() {
        let mut rows = Vec::new();
        if let Some(g) = sw.get("goal_line").or_else(|| sw.get("goal_title")).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            rows.push(format!("goal: {}", clean(g)));
        }
        if sw.get("remote").and_then(Value::as_bool) == Some(true) {
            rows.push("remote swarm anchor".to_owned());
        }
        for m in sw.get("members").map(arr).unwrap_or_default() {
            let name = clean(m["name"].as_str().unwrap_or_default());
            let phase = clean(m["phase"].as_str().unwrap_or_default());
            let role = m["role"].as_str().unwrap_or_default();
            let model = m["model"].as_str().unwrap_or_default();
            let meta: Vec<String> = [role, model].into_iter().filter(|s| !s.is_empty()).map(clean).collect();
            let extra = m["doing"].as_str().or_else(|| m["task"].as_str()).filter(|s| !s.is_empty())
                .map(|s| format!(" — {}", text::truncate_chars(&clean(s), 80, "…"))).unwrap_or_default();
            let meta_s = if meta.is_empty() { String::new() } else { format!(" ({})", meta.join(", ")) };
            rows.push(format!("{name} [{phase}]{meta_s}{extra}"));
        }
        let posts = sw.get("posts").map(arr).unwrap_or_default();
        if !posts.is_empty() {
            rows.push(String::new());
            for p in posts.iter().rev().take(5).rev() {
                let tag = p["tag"].as_str().filter(|s| !s.is_empty()).map(|t| format!(" [{t}]")).unwrap_or_default();
                let txt = text::truncate_chars(&clean(p["text"].as_str().unwrap_or_default()), 96, "…");
                rows.push(format!("#{} {}{tag}: {txt}", p["seq"].as_u64().unwrap_or(0), clean(p["agent"].as_str().unwrap_or_default())));
            }
        }
        section(&mut out, "Swarm", &rows)?;
    }
    section(&mut out, "Delegation", &arr(&more["delegation_log"]).iter().rev().take(40).rev()
        .map(|a| format!("{:<11} {}", a["at"].as_u64().map(crate::cli::ago).unwrap_or_default(), clean(a["text"].as_str().unwrap_or_default()))).collect::<Vec<_>>())?;
    section(&mut out, "Its own list", &arr(&more["todos"]).iter().map(|td| {
        let m = match td["status"].as_str() { Some("completed") => "x", Some("in_progress") => ">", _ => " " };
        format!("[{m}] {}", clean(td["content"].as_str().unwrap_or_default()))
    }).collect::<Vec<_>>())?;
    for c in arr(&more["results"]["ran"]).iter().filter(|c| c["ok"] == false) {
        let heading = format!("Failed check: {}", clean(c["command"].as_str().unwrap_or_default()));
        writeln!(out, "\n  {heading}")?;
        for l in c["tail"].as_str().unwrap_or_default().lines() { writeln!(out, "    {}", clean(l))?; }
    }
    section(&mut out, "Latest events", &events.iter().map(|e| format!("{:>6}  {:<10} {}", e.id, e.kind, text::clip_chars(&clean(&e.data), 100))).collect::<Vec<_>>())
}

pub fn watch(db: &mut Board) -> Result<()> {
    ensure!(io::stdout().is_terminal(), "Use list --json for a machine-readable snapshot");
    if interactive() && io::stdin().is_terminal() { return desk::open(db); }
    let (mut last, mut seen, mut looked) = (None, None, std::time::Instant::now());
    loop {
        let version = db.data_version().ok();
        let live_due = looked.elapsed() >= Duration::from_secs(2)
            && (version.is_none() || last.as_ref().is_some_and(desk::needs_live_poll));
        if last.is_none() || version != seen || live_due {
            (seen, looked) = (version, std::time::Instant::now());
            let board = db.snapshot()?;
            if last.as_ref() != Some(&board) {
                if interactive() { print!("\x1b[2J\x1b[H"); }
                show(&board)?;
                println!("\nCtrl+C closes this board. Run watch again to reconnect.");
                io::stdout().flush()?;
                last = Some(board);
            }
        }
        thread::sleep(Duration::from_millis(750));
    }
}
