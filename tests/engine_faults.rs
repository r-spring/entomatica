//! Faults of the engine found by the test-and-fix run of 25 December, each shown through the command
//! itself or the board's own file. No provider, network, editor or model.

use rusqlite::Connection;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run(project: &Path, task: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_entomatica"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.current_dir(project)
        .env("ENTOMATICA_HOME", project.parent().unwrap().join("home"))
        .env_remove("ENTOMATICA_PROJECT")
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .stdin(Stdio::null())
        .args(args);
    if let Some(id) = task {
        cmd.env("ENTOMATICA_TASK", id).env("ENTOMATICA_ATTEMPT", "1");
    }
    cmd.output().unwrap()
}

fn ok(project: &Path, args: &[&str]) -> String {
    let out = run(project, None, args);
    assert!(out.status.success(), "{args:?} failed\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn board() -> (tempfile::TempDir, PathBuf, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    ok(&project, &["init", "2"]);
    let db = Connection::open(project.join(".entomatica/board.sqlite3")).unwrap();
    (temp, project, db)
}

// A task that was carried on in a new conversation, whose panel never opened: the start is taken
// back, by itself or by the user, and the next one still begins with what the user wrote.
#[test]
fn a_start_that_never_opened_keeps_what_the_task_carries_on_with() {
    for taken_back_by_hand in [true, false] {
        let (_temp, project, db) = board();
        ok(&project, &["add", "--provider", "codex", "--place", "panel", "--prompt", "Build it", "One"]);
        db.execute_batch("UPDATE tasks SET state='starting', attempt=2 WHERE id=1;
            INSERT INTO facts(task,key,value) VALUES (1,'continue','{\"attempt\":2,\"prompt\":\"Carry on with the roof\"}');").unwrap();
        let issued = if taken_back_by_hand { "unixepoch()" } else { "0" };
        db.execute(&format!("INSERT INTO tickets(task,attempt,key,issued) VALUES (1,2,'k',{issued})"), []).unwrap();
        if taken_back_by_hand { ok(&project, &["requeue", "1"]); } else { ok(&project, &["show", "1"]); }
        let (state, attempt): (String, u32) = db.query_row("SELECT state, attempt FROM tasks", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((state.as_str(), attempt), ("queued", 2));
        let kept: String = db.query_row("SELECT value FROM facts WHERE key='continue'", [], |r| r.get(0)).unwrap();
        let kept: Value = serde_json::from_str(&kept).unwrap();
        assert_eq!((&kept["attempt"], &kept["prompt"]), (&3.into(), &"Carry on with the roof".into()), "by hand: {taken_back_by_hand}");
    }
}

// Reading marks messages as read, so a session reads its own and nobody else's.
#[test]
fn a_session_cannot_read_away_another_tasks_messages() {
    let (_temp, project, _db) = board();
    ok(&project, &["add", "One"]);
    ok(&project, &["add", "Two"]);
    ok(&project, &["send", "2", "--text", "Mind the cat"]);
    let out = run(&project, Some("1"), &["receive", "2"]);
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(ok(&project, &["receive", "2"]).contains("Mind the cat"));
}

// A Finish that stopped says where: "stopped while bringing the work into the project". That is no merge.
#[test]
fn a_finish_that_stopped_is_not_a_merge() {
    let (_temp, project, db) = board();
    ok(&project, &["add", "Paint the shed"]);
    ok(&project, &["done", "1"]);
    db.execute("INSERT INTO events(task,kind,data) VALUES (1,'finish','stopped while bringing the work into the project')", []).unwrap();
    db.execute("INSERT INTO events(task,kind,data) VALUES (1,'discard','')", []).unwrap();
    let kept = ok(&project, &["reference", "1"]);
    assert!(kept.contains("discarded") && !kept.contains("merged"), "{kept}");
}

// The board that setup makes is as ready as the one init makes, in the folder that was named.
#[test]
fn setup_makes_a_board_that_can_start_tasks_in_the_folder_named() {
    let temp = tempfile::tempdir().unwrap();
    let (here, named) = (temp.path().join("here"), temp.path().join("named"));
    for dir in [&here, &named] { std::fs::create_dir(dir).unwrap(); }
    ok(&here, &["--project", named.to_str().unwrap(), "setup"]);
    assert!(!here.join(".entomatica").exists());
    assert!(named.join(".entomatica/board.sqlite3").is_file());
    ok(&named, &["add", "One"]);
    let said = run(&named, None, &["start", "1", "--", "no-such-program-of-ours"]);
    let said = String::from_utf8_lossy(&said.stderr).into_owned();
    assert!(!said.contains("trust"), "{said}");
}
