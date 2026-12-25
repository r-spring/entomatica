//! A look at what this computer and this board need before a task can run, and at what earlier
//! work left behind. It only reads: nothing is installed, stopped, removed or repaired.
//!
//! The idea, and the checks for git, long paths and each provider's program, follow
//! `src/env-doctor.ts`; looking for what a task left behind follows the
//! detection half of `src/park-sweep.ts`. Both are from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). The code is new. What the original did and this does not: it parks no task and sweeps
//! no process, and it has no checks for Node, WSL or speech, which this command does not use.
use crate::board::Board;
use crate::session::{branched, folder, git, plain};
use crate::{home, program, provider};
use anyhow::Result;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

fn item(id: &str, label: &str, status: &str, text: impl Into<String>) -> Value {
    json!({ "id": id, "label": label, "status": status, "text": text.into() })
}

fn shown(path: &Path) -> String {
    plain(path).to_string_lossy().replace('\\', "/")
}

fn machine(at: &Path, checks: &mut Vec<Value>) {
    match program::find(OsStr::new("git")) {
        Ok(found) => {
            let version = program::windowless(&mut Command::new(&found))
                .arg("--version")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
            match version {
                Some(version) => checks.push(item("git", "Git", "ok", format!("{version} ({})", shown(&found)))),
                None => checks.push(item(
                    "git",
                    "Git",
                    "warn",
                    format!("Found at {}, and it did not answer --version", shown(&found)),
                )),
            }
            if cfg!(windows) {
                let long = git(at)
                    .args(["config", "--get", "core.longpaths"])
                    .output()
                    .ok()
                    .map(|out| String::from_utf8_lossy(&out.stdout).trim().eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                checks.push(if long {
                    item("long-paths", "Long paths in Git", "ok", "core.longpaths is on")
                } else {
                    item(
                        "long-paths",
                        "Long paths in Git",
                        "warn",
                        "core.longpaths is off. A task's own folder is deep inside the project, and Windows refuses a path over 260 characters without it: git config --global core.longpaths true",
                    )
                });
            }
        }
        Err(_) => checks.push(item(
            "git",
            "Git",
            "missing",
            "git was not found on the PATH. A task in its own worktree, finish, merge and discard all need it",
        )),
    }
    for (name, label) in [
        ("claude", "Claude Code"),
        ("codex", "Codex"),
        ("grok", "Grok"),
        ("antigravity", "Antigravity"),
    ] {
        checks.push(match provider::located(name) {
            Ok(found) => item(name, label, "ok", shown(&found)),
            Err(_) => item(
                name,
                label,
                "missing",
                format!("Its program was not found, so a task with --provider {name} cannot start"),
            ),
        });
    }
    let wrapper = if cfg!(windows) { "entomatica-claude.exe" } else { "entomatica-claude" };
    let beside = std::env::current_exe().ok().map(|me| me.with_file_name(wrapper));
    checks.push(match beside.filter(|path| path.is_file()) {
        Some(found) => item("panel", "Claude's panel wrapper", "ok", shown(&found)),
        None => item(
            "panel",
            "Claude's panel wrapper",
            "missing",
            format!("{wrapper} is not beside this command, so Claude's editor panel cannot be connected"),
        ),
    });
    let shells: &[&str] = if cfg!(windows) { &["pwsh", "powershell"] } else { &["sh"] };
    checks.push(
        match shells.iter().find_map(|name| program::find(OsStr::new(name)).ok()) {
            Some(found) => item("shell", "Shell for checks", "ok", shown(&found)),
            None => item(
                "shell",
                "Shell for checks",
                "warn",
                format!("{} was not found, so a task's checks cannot run", shells.join(" or ")),
            ),
        },
    );
    checks.push(match home::dir() {
        Ok(dir) => item("home", "This user's Entomatica folder", "ok", shown(&dir)),
        Err(error) => item("home", "This user's Entomatica folder", "missing", format!("{error:#}")),
    });
    // F183: warn when CLAUDE.md or AGENTS.md exceeds the context instruction threshold.
    checks.extend(crate::transcripts::doctor_instruction_checks(at));
}

fn board(db: &mut Board, checks: &mut Vec<Value>) -> Result<()> {
    let project = db.project.clone();
    checks.push(if home::trusted(db)? {
        item("trust", "Trust", "ok", "This board may start what it stores on this computer")
    } else {
        item(
            "trust",
            "Trust",
            "warn",
            "This board is not trusted here, so it starts nothing from what it stores. If it is yours: entomatica trust",
        )
    });
    let snapshot = db.snapshot_readonly()?;
    checks.push(item(
        "slots",
        "Slots",
        "ok",
        format!(
            "{} of {} in use, {} task{}",
            snapshot.occupied,
            snapshot.limit,
            snapshot.tasks.len(),
            if snapshot.tasks.len() == 1 { "" } else { "s" }
        ),
    ));
    for task in &snapshot.tasks {
        if task.state == "interrupted" {
            checks.push(item(
                "interrupted",
                "A session that lost its owner",
                "warn",
                format!(
                    "#{} \"{}\": look at its terminal and its program, then  entomatica resolve {}",
                    task.id, task.title, task.id
                ),
            ));
        }
        // A task that worked in a folder of its own, and has its branch but no longer the folder.
        if task.isolated
            && task.state != "done"
            && branched(&project, &format!("entomatica/{}", task.id))
            && !folder(&project, task.id).is_dir()
        {
            checks.push(item(
                "no-folder",
                "A task whose folder is gone",
                "warn",
                format!(
                    "#{} \"{}\" has its branch and no folder. Starting it again makes the folder; entomatica finish {} brings the branch in",
                    task.id, task.title, task.id
                ),
            ));
        }
    }
    let known = |id: u32| snapshot.tasks.iter().any(|task| task.id == id);
    // What a deleted task, or a start that went wrong, left where tasks keep their folders.
    if let Ok(entries) = std::fs::read_dir(project.join(".entomatica").join("worktrees")) {
        let mut left: Vec<u32> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .filter(|id| !known(*id))
            .collect();
        left.sort_unstable();
        for id in left {
            checks.push(item(
                "left-folder",
                "A folder no task owns",
                "warn",
                format!(
                    "{} belongs to no task. Nothing removes it for you. If it holds nothing you want: git worktree remove .entomatica/worktrees/{id}",
                    shown(&folder(&project, id))
                ),
            ));
        }
    }
    let branches = git(&project)
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads/entomatica/"])
        .output();
    match branches {
        Ok(out) if out.status.success() => {
            for name in String::from_utf8_lossy(&out.stdout).lines() {
                let id = name.strip_prefix("entomatica/").and_then(|n| n.parse::<u32>().ok());
                if id.is_some_and(|id| !known(id)) {
                    checks.push(item(
                        "left-branch",
                        "A branch no task owns",
                        "warn",
                        format!("{name} belongs to no task. If its work is merged or unwanted: git branch -d {name}"),
                    ));
                }
            }
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let detail = if err.is_empty() {
                format!("git for-each-ref exited with {}", out.status)
            } else {
                format!("git for-each-ref failed: {err}")
            };
            checks.push(item("left-branch", "Branches left behind", "warn", detail));
        }
        Err(error) => {
            checks.push(item(
                "left-branch",
                "Branches left behind",
                "warn",
                format!("Could not run git for-each-ref: {error}"),
            ));
        }
    }
    let failures = crate::faults::read(db, 500).map(|all| all.len()).unwrap_or(0);
    if failures > 0 {
        checks.push(item(
            "errors",
            "Failures on record",
            "ok",
            format!(
                "{failures}{}: entomatica errors",
                if failures == 500 { " or more" } else { "" }
            ),
        ));
    }
    Ok(())
}

/// Everything the doctor looks at, for a client or for `print`.
pub fn report(db: Option<&mut Board>, at: &Path) -> Result<Value> {
    let mut checks = Vec::new();
    machine(at, &mut checks);
    let project = match db {
        Some(db) => {
            board(db, &mut checks)?;
            Some(shown(&db.project))
        }
        None => None,
    };
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "project": project,
        "checks": checks,
    }))
}

pub fn print(report: &Value) {
    println!("entomatica {}", report["version"].as_str().unwrap_or_default());
    match report["project"].as_str() {
        Some(project) => println!("Board: {project}"),
        None => println!("No board here. Make one with  entomatica init"),
    }
    let mut wrong = 0;
    for check in report["checks"].as_array().into_iter().flatten() {
        let status = check["status"].as_str().unwrap_or_default();
        if status != "ok" {
            wrong += 1;
        }
        println!(
            "  {:<8}{}: {}",
            status,
            check["label"].as_str().unwrap_or_default(),
            check["text"].as_str().unwrap_or_default()
        );
    }
    if wrong == 0 {
        println!("Nothing needs doing.");
    } else {
        println!("{wrong} to look at. Nothing was changed.");
    }
}
