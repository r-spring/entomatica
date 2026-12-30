//! A read-only look at what this computer and this board need before a task can run, and at what
//! earlier work left behind. Nothing is installed, stopped, removed or repaired.
//!
//! Checks follow `src/env-doctor.ts` and the detection half of `src/park-sweep.ts`, from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). Clean Rust implementation; parks no task, sweeps no process, skips Node/WSL/speech.
use crate::board::Board;
use crate::session::folder;
use crate::util::{path, proc};
use crate::{home, program, provider};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

fn item(id: &str, label: &str, status: &str, text: impl Into<String>) -> Value { json!({ "id": id, "label": label, "status": status, "text": text.into() }) }
fn shown(p: &Path) -> String { path::forward(&path::plain_path(p)) }

fn machine(at: &Path, checks: &mut Vec<Value>) {
    match program::find(OsStr::new("git")) {
        Ok(found) => {
            let ver = proc::windowless(&mut Command::new(&found)).arg("--version").output().ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
            checks.push(match ver {
                Some(v) => item("git", "Git", "ok", format!("{v} ({})", shown(&found))),
                None => item("git", "Git", "warn", format!("Found at {}, and it did not answer --version", shown(&found))),
            });
            if cfg!(windows) {
                let long = proc::git_opt(at, &["config", "--type=bool", "--get", "core.longpaths"]).is_some_and(|s| s.eq_ignore_ascii_case("true"));
                checks.push(if long {
                    item("long-paths", "Long paths in Git", "ok", "core.longpaths is on")
                } else {
                    item("long-paths", "Long paths in Git", "warn", "core.longpaths is off. A task's own folder is deep inside the project, and Windows refuses a path over 260 characters without it: git config --global core.longpaths true")
                });
            }
        }
        Err(_) => checks.push(item("git", "Git", "missing", "git was not found on the PATH. A task in its own worktree, finish, merge and discard all need it")),
    }
    for (name, label) in [("claude", "Claude Code"), ("codex", "Codex"), ("grok", "Grok"), ("antigravity", "Antigravity")] {
        checks.push(match provider::located(name) {
            Ok(p) => item(name, label, "ok", shown(&p)),
            Err(_) => item(name, label, "missing", format!("Its program was not found, so a task with --provider {name} cannot start")),
        });
    }
    let wrapper = if cfg!(windows) { "entomatica-claude.exe" } else { "entomatica-claude" };
    checks.push(match std::env::current_exe().ok().map(|me| me.with_file_name(wrapper)).filter(|p| path::is_executable_file(p)) {
        Some(p) => item("panel", "Claude's panel wrapper", "ok", shown(&p)),
        None => item("panel", "Claude's panel wrapper", "missing", format!("{wrapper} is not beside this command, so Claude's editor panel cannot be connected")),
    });
    let shells: &[&str] = if cfg!(windows) { &["pwsh", "powershell"] } else { &["sh"] };
    checks.push(match shells.iter().find_map(|s| program::find(OsStr::new(s)).ok()) {
        Some(p) => item("shell", "Shell for checks", "ok", shown(&p)),
        None => item("shell", "Shell for checks", "warn", format!("{} was not found, so a task's checks cannot run", shells.join(" or "))),
    });
    checks.push(match home::dir() {
        Ok(d) => item("home", "This user's Entomatica folder", "ok", shown(&d)),
        Err(e) => item("home", "This user's Entomatica folder", "missing", format!("{e:#}")),
    });
    checks.extend(crate::transcripts::doctor_instruction_checks(at));
}

fn board(db: &mut Board, checks: &mut Vec<Value>) -> Result<()> {
    let project = db.project.clone();
    checks.push(if home::trusted(db)? {
        item("trust", "Trust", "ok", "This board may start what it stores on this computer")
    } else {
        item("trust", "Trust", "warn", "This board is not trusted here, so it starts nothing from what it stores. If it is yours: entomatica trust")
    });
    let snap = db.snapshot_readonly()?;
    checks.push(item("slots", "Slots", "ok", format!("{} of {} in use, {} task{}", snap.occupied, snap.limit, snap.tasks.len(), if snap.tasks.len() == 1 { "" } else { "s" })));
    let mut branch_ids = HashSet::new();
    let mut branch_names = Vec::new();
    let mut branch_err = None;
    match proc::git_cmd(&project).args(["for-each-ref", "--format=%(refname:short)", "refs/heads/entomatica/"]).output() {
        Ok(out) if out.status.success() => {
            for name in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(id) = name.strip_prefix("entomatica/").and_then(|n| n.parse::<u32>().ok()) {
                    branch_ids.insert(id);
                    branch_names.push((id, name.to_owned()));
                }
            }
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            branch_err = Some(if err.is_empty() { format!("git for-each-ref exited with {}", out.status) } else { format!("git for-each-ref failed: {err}") });
        }
        Err(e) => branch_err = Some(format!("Could not run git for-each-ref: {e}")),
    }
    for t in &snap.tasks {
        if t.state == "interrupted" { checks.push(item("interrupted", "A session that lost its owner", "warn", format!("#{} \"{}\": look at its terminal and its program, then  entomatica resolve {}", t.id, t.title, t.id))); }
        if t.isolated && t.state != "done" && branch_ids.contains(&t.id) && !folder(&project, t.id).is_dir() {
            checks.push(item("no-folder", "A task whose folder is gone", "warn", format!("#{} \"{}\" has its branch and no folder. Starting it again makes the folder; entomatica finish {} brings the branch in", t.id, t.title, t.id)));
        }
    }
    for t in snap.tasks.iter().filter(|t| t.isolated && t.state == "done") {
        let left = folder(&project, t.id);
        if path::is_symlink_or_reparse(&left) || left.join(".git").symlink_metadata().is_ok() { continue; }
        let Ok(mut inside) = std::fs::read_dir(&left) else { continue };
        checks.push(item("finished-folder", "A finished task's folder is still there", "warn", if inside.next().is_none() {
            format!("{} is empty. A program may still be in it. To remove it: entomatica sweep", shown(&left))
        } else {
            format!("{} is no longer a Git worktree and holds files. Keep what you want from it, then delete it", shown(&left))
        }));
    }
    let known = |id: u32| snap.tasks.iter().any(|t| t.id == id);
    let wt_dir = project.join(".entomatica").join("worktrees");
    if !path::is_symlink_or_reparse(&wt_dir) {
        if let Ok(entries) = std::fs::read_dir(&wt_dir) {
            let mut left: Vec<u32> = entries.flatten().filter(|e| !path::is_symlink_or_reparse(&e.path()) && e.path().is_dir())
                .filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|id| !known(*id)).collect();
            left.sort_unstable();
            for id in left {
                checks.push(item("left-folder", "A folder no task owns", "warn", format!("{} belongs to no task. Nothing removes it for you. If it holds nothing you want: git worktree remove .entomatica/worktrees/{id}", shown(&folder(&project, id)))));
            }
        }
    }
    match branch_err {
        None => for (id, name) in branch_names {
            if !known(id) { checks.push(item("left-branch", "A branch no task owns", "warn", format!("{name} belongs to no task. If its work is merged or unwanted: git branch -d {name}"))); }
        },
        Some(detail) => checks.push(item("left-branch", "Branches left behind", "warn", detail)),
    }
    let failures = crate::faults::read(db, 500).map(|a| a.len()).unwrap_or(0);
    if failures > 0 {
        checks.push(item("errors", "Failures on record", "ok", format!("{failures}{}: entomatica errors", if failures == 500 { " or more" } else { "" })));
    }
    Ok(())
}

pub fn report(db: Option<&mut Board>, at: &Path) -> Result<Value> {
    let mut checks = Vec::new();
    machine(at, &mut checks);
    let project = match db { Some(db) => { board(db, &mut checks)?; Some(shown(&db.project)) } None => None };
    Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "project": project, "checks": checks }))
}

pub fn report_with_error(at: &Path, err: &str) -> Result<Value> {
    let mut checks = Vec::new();
    machine(at, &mut checks);
    checks.push(item("board", "Board database", "warn", format!("Could not open board read-only: {err}")));
    Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "project": Some(shown(at)), "checks": checks }))
}
pub fn print(report: &Value) {
    println!("entomatica {}", report["version"].as_str().unwrap_or_default());
    match report["project"].as_str() { Some(p) => println!("Board: {p}"), None => println!("No board here. Make one with  entomatica init") }
    let mut wrong = 0;
    for c in report["checks"].as_array().into_iter().flatten() {
        let status = c["status"].as_str().unwrap_or_default();
        if status != "ok" { wrong += 1; }
        println!("  {status:<8}{}: {}", c["label"].as_str().unwrap_or_default(), c["text"].as_str().unwrap_or_default());
    }
    if wrong == 0 { println!("Nothing needs doing."); } else { println!("{wrong} to look at. Nothing was changed."); }
}
