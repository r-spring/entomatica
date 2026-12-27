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

fn title_of(db: &Connection) -> String { db.query_row("SELECT title FROM tasks WHERE id=1", [], |r| r.get(0)).unwrap() }

// A command that is refused halfway has changed nothing.
#[test]
fn a_refused_edit_or_continue_changes_nothing() {
    let (_temp, project, db) = board();
    ok(&project, &["add", "--provider", "claude", "--prompt", "Build it", "One"]);
    assert!(!run(&project, None, &["edit", "1", "--title", "Two", "--deliver", "3"]).status.success());
    assert_eq!(title_of(&db), "One");

    db.execute_batch("UPDATE tasks SET state='review', attempt=1, session='s1' WHERE id=1;
        CREATE TRIGGER no_room BEFORE INSERT ON facts WHEN NEW.key='continue' BEGIN SELECT RAISE(ABORT,'disk full'); END;").unwrap();
    assert!(!run(&project, None, &["continue", "1", "--model", "opus", "--prompt", "Go on"]).status.success());
    let (state, session, model): (String, String, String) = db.query_row("SELECT state,session,model FROM tasks", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((state.as_str(), session.as_str(), model.as_str()), ("review", "s1", ""));
}

// Notes added at the same moment, by the page and by a terminal, are all kept.
#[test]
fn review_notes_added_at_once_are_all_kept() {
    let (_temp, project, _db) = board();
    ok(&project, &["add", "One"]);
    std::thread::scope(|scope| {
        for n in 1..=12 {
            let project = &project;
            scope.spawn(move || ok(project, &["review", "note", "1", "--file", "a.txt", "--line", &n.to_string(), "--text", "Mind this"]));
        }
    });
    let notes: Value = serde_json::from_str(&ok(&project, &["review", "notes", "1"])).unwrap();
    assert_eq!(notes.as_array().unwrap().len(), 12);
}

// The number of a task that is not there may be the next one's.
#[test]
fn nothing_is_linked_to_a_task_that_does_not_exist() {
    let (temp, project, db) = board();
    std::fs::write(temp.path().join("note.md"), "# Note").unwrap();
    let folder = temp.path().to_str().unwrap();
    for args in [
        &["issues", "link", "9", "4"][..],
        &["context", "asana", "link", "9", "--task", "123"],
        &["context", "obsidian", "link", "9", "--folder", folder, "--note", "note.md"],
        &["context", "obsidian", "create", "9", "--folder", folder, "--title", "Plan"],
    ] {
        assert!(!run(&project, None, args).status.success(), "{args:?}");
    }
    assert_eq!(db.query_row("SELECT count(*) FROM facts WHERE task=9", [], |r| r.get::<_, u32>(0)).unwrap(), 0);
    let notes = std::fs::read_dir(temp.path()).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "md"));
    assert_eq!(notes.count(), 1);
}

#[test]
fn waiting_ends_for_a_task_that_is_done_and_takes_any_time() {
    let (_temp, project, _db) = board();
    ok(&project, &["add", "One"]);
    ok(&project, &["done", "1"]);
    let began = std::time::Instant::now();
    assert!(ok(&project, &["wait", "--ids", "1", "--timeout", "20"]).contains("through"));
    assert!(!run(&project, None, &["wait", "--ids", "7", "--timeout", "20"]).status.success());
    assert!(began.elapsed().as_secs() < 15);
    // Something has happened already, so it ends at once, whatever time it was given.
    assert!(ok(&project, &["wait", "--after", "0", "--timeout", &u64::MAX.to_string()]).contains("done"));
}

#[test]
fn a_prompt_file_and_a_parent_are_read_as_written() {
    let (temp, project, db) = board();
    let file = temp.path().join("prompt.md");
    std::fs::write(&file, "\u{feff}Fix the shed").unwrap();
    ok(&project, &["add", "--prompt-file", file.to_str().unwrap()]);
    let (title, prompt): (String, String) = db.query_row("SELECT title,prompt FROM tasks", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((title.as_str(), prompt.as_str()), ("Fix the shed", "Fix the shed"));
    // After "--" there are no options, so a parent named there is not one that was checked.
    let out = run(&project, None, &["profiles", "apply", "--", "1", "review", "--parent", "999"]);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("before --"), "{said}");
}

#[test]
fn a_posted_message_in_json_is_only_json() {
    let (_temp, project, _db) = board();
    ok(&project, &["add", "One"]);
    let said = ok(&project, &["chat", "post", "--to", "1", "--priority", "--json", "Mind the cat"]);
    serde_json::from_str::<Value>(&said).unwrap_or_else(|e| panic!("{e}: {said}"));
}

// Two plans of the same bytes are two plans: each has an approval of its own.
#[test]
fn a_copy_of_a_plan_is_approved_by_itself() {
    let (_temp, project, _db) = board();
    let folder = project.join(".entomatica/plans/shared");
    std::fs::create_dir_all(&folder).unwrap();
    let plan = r#"{"v":1,"name":"Ship","review":"model","provider":"claude","steps":[{"id":"one","title":"One","goal":"Begin"}]}"#;
    let snapshot = |name: &str| {
        std::fs::write(folder.join(name), plan).unwrap();
        let out: Value = serde_json::from_str(&ok(&project, &["plans", "approve", name, "--json"])).unwrap();
        out["snapshot"].as_str().unwrap().to_owned()
    };
    let (first, second) = (snapshot("a.plan.json"), snapshot("b.plan.json"));
    assert_ne!(first, second);
    let approval: Value = serde_json::from_slice(&std::fs::read(Path::new(&second).join("approval.json")).unwrap()).unwrap();
    assert!(approval["plan"].as_str().unwrap().contains("b.plan.json"));
    ok(&project, &["plans", "run", &second]);
}

fn vault_record(db: &Connection) -> Value {
    let text: String = db.query_row("SELECT value FROM facts WHERE key='vault'", [], |r| r.get(0)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_vault_upload_that_never_started_can_be_tried_again() {
    let (temp, project, db) = board();
    for args in [&["init", "-q", "-b", "main"][..], &["commit", "-q", "--allow-empty", "-m", "One"]] {
        let git = Command::new("git").arg("-C").arg(&project).args(["-c", "user.name=T", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
        assert!(git.status.success());
    }
    ok(&project, &["add", "One"]);
    let helper = temp.path().join(if cfg!(windows) { "helper.exe" } else { "helper" });
    std::fs::write(&helper, "this is no program").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    ok(&project, &["vault", "set", "--command", helper.to_str().unwrap(), "--target", "box"]);
    run(&project, None, &["vault", "upload", "1"]);
    let mut record = vault_record(&db);
    assert_eq!((&record["state"], &record["uncertain"]), (&"pending".into(), &false.into()), "{record}");
    // One that was cut off is not repeated by itself, but is when the user says so.
    record["state"] = "uploading".into();
    record["uncertain"] = true.into();
    db.execute("UPDATE facts SET value=?1 WHERE key='vault'", [record.to_string()]).unwrap();
    let refused = String::from_utf8(run(&project, None, &["vault", "upload", "1"]).stderr).unwrap();
    assert!(refused.contains("--again"), "{refused}");
    run(&project, None, &["vault", "upload", "1", "--again"]);
    assert_eq!(vault_record(&db)["uncertain"], false);
}

// How a task was changed between its tries is counted from its events.
#[test]
fn a_new_model_or_effort_for_a_task_that_has_run_is_an_event() {
    let (_temp, project, db) = board();
    ok(&project, &["add", "--provider", "claude", "--model", "sonnet", "--effort", "low", "One"]);
    ok(&project, &["edit", "1", "--model", "opus"]);
    db.execute_batch("UPDATE tasks SET state='review', attempt=1 WHERE id=1").unwrap();
    ok(&project, &["edit", "1", "--model", "opus", "--effort", "high", "--title", "Two"]);
    let events: Vec<String> = db.prepare("SELECT data FROM events WHERE kind='edit'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let events: Vec<Value> = events.iter().map(|e| serde_json::from_str(e).unwrap()).collect();
    assert_eq!(events, [serde_json::json!({ "effort": { "from": "low", "to": "high" } })]);
}
