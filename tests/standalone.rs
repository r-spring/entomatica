//! Two real PTYs with a local echo program. No providers, network, editor or installed application.
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");
const WAIT: Duration = Duration::from_secs(30);

// Every command in a test keeps its per-user files in the test's own folder, beside the project
// so that the project holds nothing the user did not put there.
fn home(dir: &Path) -> std::path::PathBuf {
    dir.parent().unwrap().join("home")
}

fn project(temp: &tempfile::TempDir) -> std::path::PathBuf {
    let dir = temp.path().join("project");
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn invoke(dir: &Path, args: &[&str]) -> Output {
    // The project is named outright, so that no command here can ever find a board above this
    // folder: the one this test is itself running from.
    Command::new(CLI)
        .current_dir(dir)
        .env("ENTOMATICA_HOME", home(dir))
        .env("ENTOMATICA_PROJECT", dir)
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

// The arguments that make this test binary behave as the program in a session.
fn fixture() -> Vec<String> {
    let mut all = vec![std::env::current_exe()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()];
    all.extend(
        [
            "--exact",
            "interactive_fixture",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]
        .map(String::from),
    );
    all
}

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(scratch)
        .unwrap()
}

fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "Timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = invoke(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn board(dir: &Path) -> Value {
    serde_json::from_str(&ok(dir, &["list", "--json"])).unwrap()
}

// This test binary doubles as the program attached to the agent's terminal.
#[test]
#[ignore = "only executed by the PTY fixture"]
fn interactive_fixture() {
    assert!(
        std::env::current_dir()
            .unwrap()
            .join("session-test-root")
            .exists()
            || std::env::current_dir()
                .unwrap()
                .join("../../../session-test-root")
                .exists()
    );
    // cmd.exe and other tools refuse a \\?\ working directory. A program must get the ordinary path.
    assert!(
        !std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .starts_with(r"\\?\"),
        "The program was started in a verbatim working directory"
    );
    println!("fixture-ready");
    io::stdout().flush().unwrap();
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    println!("ack-{}", line.trim());
    io::stdout().flush().unwrap();
    assert!(!line.trim().is_empty());
}

struct Terminal {
    child: Box<dyn Child + Send + Sync>,
    _pty: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    output: Receiver<Vec<u8>>,
    text: String,
    screen: vt100::Parser,
}

impl Terminal {
    fn open(project: &Path, target: &str) -> Self {
        let mut args = vec!["run".to_owned(), target.to_owned(), "--".to_owned()];
        args.extend(fixture());
        Self::command(project, &args)
    }

    fn command(project: &Path, args: &[String]) -> Self {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 140,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let writer = pty.master.take_writer().unwrap();
        let mut cmd = CommandBuilder::new(CLI);
        cmd.cwd(project);
        cmd.env("ENTOMATICA_HOME", home(project));
        cmd.env("ENTOMATICA_PROJECT", project);
        for name in ["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT"] {
            cmd.env_remove(name);
        }
        cmd.args(args);
        let child = pty.slave.spawn_command(cmd).unwrap();
        drop(pty.slave);
        let (send, output) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || send.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            _pty: pty.master,
            writer,
            output,
            text: String::new(),
            screen: vt100::Parser::new(40.try_into().unwrap(), 140.try_into().unwrap(), 0),
        }
    }

    fn until(&mut self, target: &str) {
        let deadline = Instant::now() + WAIT;
        // Windows may draw one line in pieces, with the cursor moved in between: the screen has it whole.
        while !self.text.contains(target) && !self.screen.screen().contents().contains(target) {
            let chunk = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("Waiting for {target}: {e}. Screen: {:?}", self.text));
            self.screen.process(&chunk);
            let chunk = String::from_utf8_lossy(&chunk).into_owned();
            // A Windows pseudo-terminal asks where the cursor is and holds all output until told.
            if chunk.contains("\x1b[6n") {
                self.writer.write_all(b"\x1b[1;1R").unwrap();
                self.writer.flush().unwrap();
            }
            self.text.push_str(&chunk);
        }
    }

    fn exit(&mut self) -> u32 {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.exit_code();
            }
            assert!(
                Instant::now() < deadline,
                "Fixture did not exit: {:?}",
                self.text
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn finish(&mut self, word: &str) {
        self.writer
            .write_all(format!("{word}\r").as_bytes())
            .unwrap();
        self.writer.flush().unwrap();
        self.until(&format!("ack-{word}"));
        assert_eq!(self.exit(), 0, "{:?}", self.text);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
    }
}

#[test]
fn independent_terminals() {
    let temp = scratch("sessions-");
    let dir = &project(&temp);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    git(&["add", "session-test-root"]);
    git(&[
        "-c",
        "user.name=Session Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Sample",
    ]);
    ok(dir, &["init", "2"]);
    assert!(board(dir)["tasks"].as_array().unwrap().is_empty());
    ok(dir, &["add", "--worktree", "One"]);
    ok(dir, &["add", "Two"]);
    ok(dir, &["add", "Three"]);
    let denied = invoke(dir, &["run", "1", "--", CLI, "--version"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("interactive terminal"));
    assert_eq!(board(dir)["occupied"], 0);

    let mut a = Terminal::open(dir, "next");
    let mut b = Terminal::open(dir, "next");
    a.until("fixture-ready");
    b.until("fixture-ready");
    // A program can print before the command has written that it started it, so the board is
    // waited for, not read once.
    until("both sessions to be marked running", || {
        let tasks = &board(dir)["tasks"];
        tasks[0]["state"] == "running" && tasks[1]["state"] == "running"
    });
    let live = board(dir);
    assert_eq!(live["occupied"], 2);
    let tasks = &live["tasks"];
    assert_ne!(tasks[0]["pid"], tasks[1]["pid"]);
    assert_eq!(tasks[2]["state"], "queued");
    assert_eq!(
        board(dir),
        live,
        "A new client must not change a live session"
    );
    assert!(!invoke(dir, &["resolve", "1"]).status.success());
    assert!(!invoke(dir, &["requeue", "1"]).status.success());

    let mut third = Terminal::open(dir, "3");
    third.until("No free slot");
    assert_ne!(third.exit(), 0);
    assert_eq!(board(dir), live);
    a.finish("north");
    assert_eq!(board(dir)["occupied"], 1);
    b.finish("south");
    assert!(!a.text.contains("south") && !b.text.contains("north"));
    assert!(dir
        .join(".entomatica/worktrees/1/session-test-root")
        .exists());
    assert_eq!(git(&["branch", "--show-current"]).trim(), "main");
    assert_eq!(board(dir)["tasks"][0]["state"], "review");
    ok(dir, &["done", "2"]);
    ok(dir, &["requeue", "1"]);
    ok(dir, &["limit", "1"]);
    let mut retry = Terminal::open(dir, "1");
    retry.until("fixture-ready");
    retry.finish("again");
    let snapshot = board(dir);
    assert_eq!(snapshot["limit"], 1);
    assert_eq!(snapshot["occupied"], 0);
    assert_eq!(snapshot["tasks"][0]["attempt"], 2);
    assert_eq!(snapshot["tasks"][1]["state"], "done");
    assert_eq!(snapshot["tasks"][2]["state"], "queued");
    assert!(!dir.join(".entomatical").exists());
    assert!(git(&["status", "--porcelain"]).trim().is_empty());
}

// Consent, pause and stop, on a session file that is invented and grows as Codex's does.
#[test]
fn measuring_needs_a_typed_yes_and_ends_when_told() {
    let temp = scratch("measure-");
    let dir = &project(&temp);
    ok(dir, &["init", "2"]);
    let measure = |args: &[&str]| -> Value {
        serde_json::from_str(&ok(dir, &[&["measure"], args].concat())).unwrap()
    };
    let start = ["measure", "start", "--provider", "codex", "--read-transcripts", "--count-starts", "--keep", "7"];
    let piped = invoke(dir, &start);
    assert!(!piped.status.success());
    assert!(String::from_utf8_lossy(&piped.stderr).contains("only in a terminal"));
    let start = start.map(str::to_owned);

    let mut refused = Terminal::command(dir, &start);
    refused.until("to agree.");
    refused.writer.write_all(b"yes\r").unwrap();
    refused.until("Nothing was started");
    assert_ne!(refused.exit(), 0);
    assert_eq!(measure(&["status"])["state"], "off");

    let mut terminal = Terminal::command(dir, &start);
    terminal.until("to agree.");
    terminal.writer.write_all(b"START MEASURING\r").unwrap();
    terminal.until("Ctrl+C stops it");
    assert_eq!(measure(&["status"])["state"], "active");
    assert!(!invoke(dir, &["measure", "delete"]).status.success());

    let session = temp.path().join("session.jsonl");
    std::fs::write(&session, include_str!("measurement/codex.jsonl")).unwrap();
    let db = rusqlite::Connection::open(dir.join(".entomatica/board.sqlite3")).unwrap();
    db.busy_timeout(WAIT).unwrap();
    db.execute("INSERT INTO facts(task,key,value) VALUES (1,'transcript.path',?1)", [session.to_str().unwrap()]).unwrap();
    db.execute("INSERT INTO tasks(id,title,isolated,state,attempt,provider,model) VALUES (1,'Invented',0,'running',1,'codex','gpt-5')", []).unwrap();
    until("both calls", || measure(&["status"])["calls"] == 2);
    ok(dir, &["measure", "verdict", "1", "pass"]);

    assert_eq!(measure(&["pause"])["state"], "paused");
    assert!(!invoke(dir, &["measure", "tag", "1", "correction"]).status.success());
    assert_eq!(measure(&["resume"])["state"], "active");
    let ended = measure(&["stop"]);
    assert_eq!(ended["state"], "off");
    assert_eq!(ended["last_stop"], "stopped");
    terminal.until("Press Enter to close");
    terminal.writer.write_all(b"\r").unwrap();
    assert_eq!(terminal.exit(), 0, "{:?}", terminal.text);

    let summary = measure(&["export"]);
    assert_eq!(summary["usage"][0]["total"]["value"], 190);
    assert_eq!(summary["outcomes"]["first_pass"], 1);
    assert_eq!(summary["coverage"]["pauses"], 1);
    assert_eq!(summary["coverage"]["cut_off"], 0);
    assert!(ok(dir, &["measure", "export", "--events"])
        .lines()
        .all(|line| serde_json::from_str::<Value>(line).is_ok()));
    assert_eq!(measure(&["delete"])["stored"]["days"], 0);
}

// Ends any session a failed check left behind, so no holder outlives the test.
struct Sessions<'a>(&'a Path, &'a [&'a str]);

impl Drop for Sessions<'_> {
    fn drop(&mut self) {
        for id in self.1 {
            let _ = invoke(self.0, &["stop", id]);
        }
    }
}

// Typing one message into a session says nothing of the others: they are still unread.
#[test]
fn a_message_typed_in_leaves_the_others_unread() {
    let temp = scratch("typed-");
    let dir = &project(&temp);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    ok(dir, &["init", "1"]);
    ok(dir, &["add", "--place", "held", "One"]);
    let _guard = Sessions(dir, &["1"]);
    let program = fixture();
    let mut args = vec!["start", "1", "--detach", "--"];
    args.extend(program.iter().map(String::as_str));
    ok(dir, &args);
    until("the program's first line", || {
        ok(dir, &["screen", "1"]).contains("fixture-ready")
    });
    let db = rusqlite::Connection::open(dir.join(".entomatica").join("board.sqlite3")).unwrap();
    db.execute("INSERT INTO notes(task,body) VALUES (1,'Left before')", []).unwrap();
    assert!(ok(dir, &["send", "1", "--text", "east"]).contains("Typed into #1"));
    let unread = ok(dir, &["receive", "1"]);
    assert!(unread.contains("Left before") && !unread.contains("east"), "{unread}");
}

// A session the command holds: started detached, read, typed into and stopped from other
// processes, and shown in a second terminal that attaches after the program began.
#[test]
fn held_session() {
    let temp = scratch("held-");
    let dir = &project(&temp);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    ok(dir, &["init", "2"]);
    ok(dir, &["add", "--place", "held", "--prompt", "Say hello", "One"]);
    ok(dir, &["add", "Two"]);
    let _guard = Sessions(dir, &["1", "2"]);
    let program = fixture();
    let start = |id: &str| {
        let mut args = vec!["start", id, "--detach", "--"];
        args.extend(program.iter().map(String::as_str));
        ok(dir, &args)
    };

    assert!(start("1").contains("Task #1 is running"));
    until("the program's first line", || {
        ok(dir, &["screen", "1"]).contains("fixture-ready")
    });
    let live = board(dir);
    assert_eq!(live["occupied"], 1);
    assert_eq!(live["tasks"][0]["state"], "running");
    assert_eq!(live["tasks"][0]["held"], true);
    assert_eq!(live["tasks"][0]["prompt"], "Say hello");
    assert_eq!(live["tasks"][1]["held"], false);
    assert!(!invoke(dir, &["screen", "2"]).status.success());

    // A terminal that attaches late is shown what is already on the screen.
    let mut viewer = Terminal::command(dir, &["attach".to_owned(), "1".to_owned()]);
    viewer.until("fixture-ready");
    ok(dir, &["type", "1", "--text", "north", "--enter"]);
    viewer.until("ack-north");
    viewer.until("Task #1 ended with exit 0");
    assert_eq!(viewer.exit(), 0, "{:?}", viewer.text);
    until("the task to reach review", || {
        board(dir)["tasks"][0]["state"] == "review"
    });
    let after = board(dir);
    assert_eq!(after["occupied"], 0);
    assert_eq!(after["tasks"][0]["held"], false);
    assert_eq!(after["tasks"][0]["exit_code"], 0);
    assert!(!invoke(dir, &["screen", "1"]).status.success());

    // Stop ends a session from outside its terminal, and that is not a failure.
    start("2");
    until("the second program", || {
        ok(dir, &["screen", "2"]).contains("fixture-ready")
    });
    ok(dir, &["stop", "2"]);
    until("the stopped task to reach review", || {
        board(dir)["tasks"][1]["state"] == "review"
    });
    assert_eq!(board(dir)["tasks"][1]["stopped"], true);
    let events = ok(dir, &["events", "2"]);
    for kind in ["\"added\"", "\"state\"", "\"stop\"", "\"exit\""] {
        assert!(events.contains(kind), "{kind} missing from {events}");
    }
}

fn git_in(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// A worktree task's work is brought into the project and its folder removed by two commands, and
// neither loses work that is not committed.
#[test]
fn worktree_merge_and_discard() {
    let temp = scratch("merge-");
    let dir = &project(&temp);
    let commit = ["-c", "user.name=Session Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm"];
    git_in(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    git_in(dir, &["add", "session-test-root"]);
    git_in(dir, &[&commit[..], &["Sample"]].concat());
    ok(dir, &["init", "1"]);
    ok(dir, &["add", "--worktree", "Feature"]);
    let _guard = Sessions(dir, &["1", "2"]);
    let mut args = vec!["start", "1", "--detach", "--"];
    let program = fixture();
    args.extend(program.iter().map(String::as_str));
    ok(dir, &args);
    until("the program's first line", || {
        ok(dir, &["screen", "1"]).contains("fixture-ready")
    });
    let tree = dir.join(".entomatica").join("worktrees").join("1");
    std::fs::write(tree.join("feature.txt"), "made by the task").unwrap();
    let busy = invoke(dir, &["merge", "1"]);
    assert!(String::from_utf8_lossy(&busy.stderr).contains("in a session"));
    ok(dir, &["type", "1", "--text", "bye", "--enter"]);
    until("the task to reach review", || {
        board(dir)["tasks"][0]["state"] == "review"
    });

    let loose = invoke(dir, &["merge", "1"]);
    assert!(!loose.status.success());
    assert!(String::from_utf8_lossy(&loose.stderr).contains("not committed"));
    assert!(!invoke(dir, &["discard", "1"]).status.success());
    assert!(tree.join("feature.txt").exists(), "Uncommitted work was lost");

    git_in(&tree, &["add", "feature.txt"]);
    git_in(&tree, &[&commit[..], &["Feature"]].concat());

    // A subtask's own folder starts from its parent's committed work, which the project does
    // not have yet. Thrown away unmerged, it needs the user's say-so.
    ok(dir, &["add", "--worktree", "--parent", "1", "Part"]);
    let mut args = vec!["start", "2", "--detach", "--"];
    args.extend(program.iter().map(String::as_str));
    ok(dir, &args);
    until("the subtask's program", || {
        ok(dir, &["screen", "2"]).contains("fixture-ready")
    });
    let part = dir.join(".entomatica").join("worktrees").join("2");
    assert!(part.join("feature.txt").exists(), "The subtask did not start from its parent");
    assert!(!dir.join("feature.txt").exists());
    ok(dir, &["type", "2", "--text", "bye", "--enter"]);
    until("the subtask to reach review", || {
        board(dir)["tasks"][1]["state"] == "review"
    });
    assert!(!invoke(dir, &["discard", "2"]).status.success());
    ok(dir, &["discard", "2", "--force"]);
    assert!(!part.exists());
    assert!(git_in(dir, &["branch", "--list", "entomatica/2"]).trim().is_empty());
    assert!(ok(dir, &["merge", "1"]).contains("Merged entomatica/1 into main"));
    assert!(dir.join("feature.txt").exists());
    ok(dir, &["discard", "1"]);
    assert!(!tree.exists());
    assert!(git_in(dir, &["branch", "--list", "entomatica/1"]).trim().is_empty());
    assert!(git_in(dir, &["status", "--porcelain"]).trim().is_empty());
    let events = ok(dir, &["events", "1"]);
    assert!(events.contains("\"merge\"") && events.contains("\"discard\""), "{events}");
}
// A repository made for a test commits under the name git already has. Where it has none, as in a
// bare container, the repository is given one of its own.
fn identity(dir: &Path) {
    let known = Command::new("git")
        .current_dir(dir)
        .args(["config", "user.email"])
        .output()
        .unwrap();
    if String::from_utf8_lossy(&known.stdout).trim().is_empty() {
        git_in(dir, &["config", "user.name", "Session Fixture"]);
        git_in(dir, &["config", "user.email", "fixture@example.invalid"]);
    }
}

fn start_fixture(dir: &Path, id: &str) {
    let mut args = vec!["start", id, "--detach", "--"];
    let program = fixture();
    args.extend(program.iter().map(String::as_str));
    ok(dir, &args);
    until("the program's first line", || {
        ok(dir, &["screen", id]).contains("fixture-ready")
    });
}

fn failure(dir: &Path, args: &[&str]) -> String {
    let out = invoke(dir, args);
    assert!(!out.status.success(), "{args:?} was expected to fail");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

// A task's number and an event's number are each given out once. A record made for one task is
// then never read as another's, and a client that reads on from the last event it saw misses
// nothing.
#[test]
fn numbers_are_given_out_once() {
    let temp = scratch("numbers-");
    let dir = &project(&temp);
    ok(dir, &["init", "2"]);
    ok(dir, &["add", "First"]);
    ok(dir, &["add", "Second"]);
    let events = |from: i64| -> Vec<Value> {
        ok(dir, &["events", "--from", &from.to_string()])
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let last = || events(0).iter().filter_map(|e| e["id"].as_i64()).max().unwrap_or(0);
    let before = last();
    ok(dir, &["delete", "2"]);
    // The newest task is gone, and the next one still gets a number of its own.
    assert!(ok(dir, &["add", "Third"]).contains("#3"));
    let after = events(before);
    assert!(
        after.iter().all(|e| e["id"].as_i64().unwrap() > before),
        "An event's number was used twice: {after:?}"
    );
    assert!(
        after.iter().any(|e| e["kind"] == "deleted" && e["task"] == 2),
        "Nothing says task 2 was deleted: {after:?}"
    );
    // A folder left behind by a task that is gone is not taken for a new task's own.
    std::fs::create_dir_all(dir.join(".entomatica").join("worktrees").join("4")).unwrap();
    assert!(ok(dir, &["add", "Fourth"]).contains("#5"));
    // With every task deleted, the count of events still does not start again.
    for id in ["5", "3", "1"] {
        ok(dir, &["delete", id]);
    }
    let floor = last();
    assert!(floor > before);
    assert!(ok(dir, &["add", "Sixth"]).contains("#6"));
    assert!(last() > floor);
}

// A task that waits for others starts only once they are done, and `next` passes it over.
#[test]
fn a_task_waits_for_others() {
    let temp = scratch("order-");
    let dir = &project(&temp);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    ok(dir, &["init", "2"]);
    ok(dir, &["add", "Later"]);
    ok(dir, &["add", "Sooner"]);
    ok(dir, &["edit", "1", "--after", "2"]);
    let _guard = Sessions(dir, &["1", "2"]);
    let task = &board(dir)["tasks"][0];
    assert_eq!(task["needs"], serde_json::json!([2]));
    assert_eq!(task["ready"], false);
    assert!(failure(dir, &["edit", "2", "--after", "1"]).contains("waits for it"));
    let mut args = vec!["start", "1", "--detach", "--"];
    let program = fixture();
    args.extend(program.iter().map(String::as_str));
    assert!(failure(dir, &args).contains("waits for #2"));
    assert_eq!(board(dir)["tasks"][0]["state"], "queued");

    // The first task in the queue is not ready, so the next one to start is the second.
    args[1] = "next";
    assert!(ok(dir, &args).contains("Task #2 is running"));
    ok(dir, &["stop", "2"]);
    until("the second task to end", || {
        board(dir)["tasks"][1]["state"] == "review"
    });
    ok(dir, &["done", "2"]);
    assert_eq!(board(dir)["tasks"][0]["ready"], true);
    // A task that is deleted holds nothing back either.
    ok(dir, &["add", "Third"]);
    ok(dir, &["edit", "1", "--after", "3"]);
    assert_eq!(board(dir)["tasks"][0]["ready"], false);
    ok(dir, &["delete", "3"]);
    assert_eq!(board(dir)["tasks"][0]["ready"], true);
}

// One step brings a worktree task's work into the project. What is loose is committed, the two
// lines of work meet in the task's folder, the checks run there, and only then does the project
// change. A file that looks like a secret, a conflict and a failed check each stop it first.
#[test]
fn finish_in_one_step() {
    let temp = scratch("finish-");
    let dir = &project(&temp);
    git_in(dir, &["init", "-q", "-b", "main"]);
    identity(dir);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    std::fs::write(dir.join("shared.txt"), "one\n").unwrap();
    git_in(dir, &["add", "."]);
    git_in(dir, &["commit", "-qm", "Sample"]);
    // Somewhere for the project's branch to be pushed: a repository of its own beside it.
    let origin = temp.path().join("origin.git");
    git_in(temp.path(), &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
    git_in(dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git_in(dir, &["push", "-q", "-u", "origin", "main"]);
    ok(dir, &["init", "1"]);
    ok(
        dir,
        &["add", "--worktree", "--check", "git rev-parse --verify no-such-thing", "Feature."],
    );
    // A session may not give a task commands that later run in the user's name.
    let from_a_session = Command::new(CLI)
        .current_dir(dir)
        .env("ENTOMATICA_HOME", home(dir))
        .env("ENTOMATICA_PROJECT", dir)
        .env("ENTOMATICA_TASK", "1")
        .args(["edit", "1", "--check", "git --version"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&from_a_session.stderr).contains("Only the user"));

    let _guard = Sessions(dir, &["1"]);
    start_fixture(dir, "1");
    let tree = dir.join(".entomatica").join("worktrees").join("1");
    std::fs::write(tree.join("feature.txt"), "made by the task").unwrap();
    std::fs::write(tree.join("shared.txt"), "task\n").unwrap();
    std::fs::write(tree.join(".env"), "KEY=1").unwrap();
    assert!(failure(dir, &["finish", "1"]).contains("in a session"));
    ok(dir, &["type", "1", "--text", "bye", "--enter"]);
    until("the task to reach review", || {
        board(dir)["tasks"][0]["state"] == "review"
    });
    let changes: Value = serde_json::from_str(&ok(dir, &["changes", "1", "--json"])).unwrap();
    assert_eq!(changes["loose"].as_array().unwrap().len(), 3, "{changes}");

    let secret = failure(dir, &["finish", "1"]);
    assert!(secret.contains(".env") && secret.contains("Nothing was changed"), "{secret}");
    std::fs::remove_file(tree.join(".env")).unwrap();

    // The project moved on in the same place. The clash stays out of the project folder, and the
    // task's folder is left as it was once its work was committed.
    std::fs::write(dir.join("shared.txt"), "project\n").unwrap();
    git_in(dir, &["commit", "-qam", "Project change"]);
    let clash = failure(dir, &["finish", "1"]);
    assert!(
        clash.contains("changed the same places")
            && clash.contains("shared.txt")
            && clash.contains("Already done: committed 2 files"),
        "{clash}"
    );
    assert_eq!(std::fs::read_to_string(dir.join("shared.txt")).unwrap().trim(), "project");
    assert!(!dir.join("feature.txt").exists());
    assert!(git_in(&tree, &["status", "--porcelain"]).trim().is_empty());
    assert!(git_in(&tree, &["log", "-1", "--format=%B"]).contains("Feature\n\nChanged (2): feature.txt, shared.txt"));
    // Settled in the task's folder, as its own session would.
    git_in(&tree, &["merge", "-q", "-X", "ours", "--no-edit", "main"]);

    let failed = failure(dir, &["finish", "1"]);
    assert!(failed.contains("A check failed"), "{failed}");
    assert!(!dir.join("feature.txt").exists());
    assert_eq!(board(dir)["tasks"][0]["checks"], "failed");
    assert_eq!(board(dir)["tasks"][0]["has_checks"], true);
    // The run says which commit it tested: the one the task's folder was on, with nothing loose.
    let shown: serde_json::Value = serde_json::from_str(&ok(dir, &["show", "1", "--json"])).unwrap();
    let tested = git_in(&tree, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(shown["detail"]["results"]["rev"], tested.trim(), "{shown}");
    assert_eq!(shown["detail"]["results"]["uncommitted"], false);
    assert!(ok(dir, &["show", "1"]).contains(&format!("failed on {}", tested.trim())));
    ok(dir, &["edit", "1", "--no-checks"]);
    assert_eq!(board(dir)["tasks"][0]["has_checks"], false);
    ok(dir, &["edit", "1", "--check", "git --version"]);
    assert_eq!(board(dir)["tasks"][0]["checks"], "");

    // Nothing reached the remote before the user said so.
    let sample = git_in(&origin, &["rev-parse", "main"]);
    assert_ne!(sample, git_in(dir, &["rev-parse", "main"]));
    // The remote has moved on, as it does when another session pushed first. Finish fetches that
    // and merges it in the task's folder.
    let slashed = |path: &Path| path.to_str().unwrap().replace('\\', "/");
    let other = temp.path().join("other");
    git_in(temp.path(), &["clone", "-q", origin.to_str().unwrap(), other.to_str().unwrap()]);
    identity(&other);
    std::fs::write(other.join("elsewhere.txt"), "pushed by someone else").unwrap();
    git_in(&other, &["add", "."]);
    git_in(&other, &["commit", "-qm", "Elsewhere"]);
    git_in(&other, &["push", "-q", "origin", "main"]);
    // And it moves once more between that fetch and the push, which git then refuses: this runs
    // as the first push begins.
    let hooks = temp.path().join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-push");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nif [ ! -e '{marker}' ]; then\n  : > '{marker}'\n  unset $(git rev-parse --local-env-vars)\n  cd '{other}' && echo late > raced.txt && git add raced.txt && git commit -qm Raced && git push -q origin main || exit 1\nfi\nexit 0\n",
            marker = slashed(&temp.path().join("raced")),
            other = slashed(&other),
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git_in(dir, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let done = ok(dir, &["finish", "1", "--push"]);
    assert!(
        done.contains("did not take the push")
            && done.contains("Finished #1")
            && done.contains("pushed to origin/main"),
        "{done}"
    );
    assert_eq!(git_in(&origin, &["rev-parse", "main"]), git_in(dir, &["rev-parse", "main"]));
    // What the remote had, before and during, is in the project folder with the task's work.
    assert!(dir.join("elsewhere.txt").exists() && dir.join("raced.txt").exists());
    assert!(dir.join("feature.txt").exists());
    assert_eq!(std::fs::read_to_string(dir.join("shared.txt")).unwrap().trim(), "task");
    assert!(!tree.exists());
    assert!(git_in(dir, &["branch", "--list", "entomatica/1"]).trim().is_empty());
    assert!(git_in(dir, &["status", "--porcelain"]).trim().is_empty());
    let task = &board(dir)["tasks"][0];
    assert_eq!(task["state"], "done");
    assert_eq!(task["checks"], "passed");
    assert_eq!(task["has_checks"], true);
    // Asked again, as a second click would, it changes nothing and records no failure. A client
    // that opened a terminal for it gets time to read why.
    let again = invoke(dir, &["finish", "1", "--pause"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("none of its work is left"));
    assert!(String::from_utf8_lossy(&again.stdout).contains("Press Enter to close."));
    let errors: Value = serde_json::from_str(&ok(dir, &["errors", "--json"])).unwrap();
    let stages: Vec<&str> = errors
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "finish" && e["task"] == 1)
        .filter_map(|e| e["stage"].as_str())
        .collect();
    assert_eq!(
        stages,
        [
            "checking the task",
            "committing the work",
            "merging the project's branch into the task's",
            "running the checks"
        ],
        "{errors}"
    );

    // The board's record of the finished task can be pointed to from another task's prompt, by
    // a command that stops answering once the record is no longer the one that was picked.
    let record: Value = serde_json::from_str(&ok(dir, &["reference", "1"])).unwrap();
    assert_eq!(record["title"], "Feature.", "{record}");
    assert_eq!(record["outcome"], "merged", "{record}");
    assert_eq!(record["checks"], "passed", "{record}");
    let commit = record["commit"].as_str().unwrap();
    assert_eq!(git_in(dir, &["cat-file", "-t", commit]).trim(), "commit", "{record}");
    let stamp = record["stamp"].as_str().unwrap().to_owned();
    assert_eq!(record["command"], format!("entomatica reference 1 {stamp}"));
    let again: Value = serde_json::from_str(&ok(dir, &["reference", "1", &stamp])).unwrap();
    assert_eq!(again, record);
    assert!(failure(dir, &["reference", "1", "not-a-stamp"]).contains("exact reference command"));

    // How tasks ended, counted by where their prompts came from: this one was typed by the user,
    // and the next is added by a session.
    let from_a_session = Command::new(CLI)
        .current_dir(dir)
        .env("ENTOMATICA_HOME", home(dir))
        .env("ENTOMATICA_PROJECT", dir)
        .env("ENTOMATICA_TASK", "1")
        .args(["add", "--prompt", "Tidy up after the feature", "Later"])
        .output()
        .unwrap();
    assert!(from_a_session.status.success(), "{}", String::from_utf8_lossy(&from_a_session.stderr));
    let table = ok(dir, &["report"]);
    assert!(table.contains("| added by a session | 1 | queued 1 | none 1 | 0 | 0 | 0 | 0 |"), "{table}");
    assert!(table.contains("| typed by the user | 1 | done 1 | passed 1 | 0 | 1 | 0 | 0 |"), "{table}");
    let report: Value = serde_json::from_str(&ok(dir, &["report", "--json"])).unwrap();
    assert_eq!(report["tasks"][0]["outcome"], "passed", "{report}");
    assert_eq!(report["tasks"][1]["outcome"], "", "{report}");
    assert!(failure(dir, &["reference", "2"]).contains("Only a task that is done"));

    ok(dir, &["edit", "1", "--prompt", "Asked for something else since"]);
    assert!(failure(dir, &["reference", "1", &stamp]).contains("has changed on this board"));
}

// A new task that looks like one still open is pointed out to whoever adds it, and added all the
// same.
#[test]
fn a_task_like_another_is_pointed_out() {
    let temp = scratch("alike-");
    let dir = &project(&temp);
    ok(dir, &["init", "2"]);
    let said = |args: &[&str]| {
        let out = invoke(dir, args);
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    assert_eq!(said(&["add", "--prompt", "See BUG-12 and src/auth/session.rs", "Login timeout"]), "");
    let file = said(&["add", "--prompt", "Look at `src/auth/session.rs`.", "Sign-in expires early"]);
    assert!(file.contains("looks like #1") && file.contains("src/auth/session.rs"), "{file}");
    let name = said(&["add", "Close bug-12"]);
    assert!(name.contains("looks like #1") && name.contains("BUG-12"), "{name}");
    // A task added with no checks has none, and the name of a standard is not the name of a
    // piece of work.
    assert_eq!(board(dir)["tasks"][2]["has_checks"], false);
    assert_eq!(said(&["add", "--prompt", "Read it as UTF-8, not gpt-6 or sha-256", "Encoding"]), "");
    assert_eq!(said(&["add", "--prompt", "UTF-8 again, with sha-256", "Checksums"]), "");
    // Any other name in capitals with a number is one, whatever its letters.
    assert_eq!(said(&["add", "Port PROJ-7 to the new parser"]), "");
    let other = said(&["add", "--prompt", "It is PROJ-7 once more.", "Parser, second pass"]);
    assert!(other.contains("looks like #6") && other.contains("PROJ-7"), "{other}");
    let words = said(&["add", "Early expires: the sign-in"]);
    assert!(words.contains("looks like #2") && words.contains("the words"), "{words}");
    assert_eq!(said(&["add", "Write the release notes"]), "");
    // Work that is done is not work in hand.
    rusqlite::Connection::open(dir.join(".entomatica").join("board.sqlite3"))
        .unwrap()
        .execute("UPDATE tasks SET state='done' WHERE id=1", [])
        .unwrap();
    let open = said(&["add", "BUG-12 again"]);
    assert!(open.contains("looks like #3") && !open.contains("#1 "), "{open}");
    assert_eq!(board(dir)["tasks"].as_array().unwrap().len(), 10);
}

// A saved prompt is filled with what is asked about now and with what the project holds that
// bears on it, found by its words: a done task, a handoff doc, a backlog row, a recorded
// decision. Building one starts nothing.
#[test]
fn a_saved_prompt_is_filled_from_the_project() {
    let temp = scratch("prompts-");
    let dir = &project(&temp);
    ok(dir, &["init", "1"]);
    std::fs::write(
        dir.join("AGENTS.md"),
        "# Rules\n\n- Never drop a handoff section when the parser fails: keep the whole doc.\n- Use plain words.\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("BACKLOG.md"),
        "| id | what | state |\n|---|---|---|\n| FR-12 | Handoff parser keeps sections after a fence | **open** |\n\n- [ ] Paint the shed\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("docs").join("handoffs")).unwrap();
    std::fs::write(
        dir.join("docs").join("handoffs").join("2026-12-01-fences.md"),
        "# Handoff: code fences in the parser\n\nThe handoff parser stops at a fence.\n",
    )
    .unwrap();
    ok(dir, &["add", "--prompt", "Make the handoff parser read sections", "Handoff parser"]);
    ok(dir, &["add", "Unrelated gardening"]);
    let db = rusqlite::Connection::open(dir.join(".entomatica").join("board.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET state='done'", []).unwrap();
    drop(db);

    assert!(ok(dir, &["prompts"]).contains("No saved prompts"));
    assert!(failure(dir, &["prompts", "save", "--name", "Fix"]).contains("needs its text"));
    let saved = ok(
        dir,
        &[
            "prompts", "save", "--name", "Fix", "--description", "Find the cause, then mend it",
            "--prompt", "Fix this: {{subject}}\n\nFind the cause before changing anything.",
            "--context", "workspace",
        ],
    );
    assert_eq!(saved.trim(), "Saved prompt fix");
    let listed: Value = serde_json::from_str(&ok(dir, &["prompts", "--json"])).unwrap();
    assert_eq!(listed[0]["id"], "fix", "{listed}");
    assert_eq!(listed[0]["context"], "workspace");
    assert_eq!(listed[0]["enabled"], true);
    // With nothing asked about, the place for it closes up and nothing is gathered.
    assert_eq!(
        ok(dir, &["prompts", "build", "fix"]).trim_end(),
        "Fix this\n\nFind the cause before changing anything."
    );

    let built: Value = serde_json::from_str(&ok(
        dir,
        &["prompts", "build", "fix", "--subject", "The handoff parser drops sections after a fence", "--json"],
    ))
    .unwrap();
    let text = built["text"].as_str().unwrap();
    assert!(
        text.starts_with("Fix this: The handoff parser drops sections after a fence\n\nFind the cause before changing anything.\n\nBackground the board gathered"),
        "{text}"
    );
    assert!(
        text.contains("The backlog's row (BACKLOG.md:3):\nFR-12: Handoff parser keeps sections after a fence · **open**"),
        "{text}"
    );
    assert!(
        text.contains("- AGENTS.md:3: Never drop a handoff section when the parser fails: keep the whole doc."),
        "{text}"
    );
    assert!(text.contains("found by matching words, not checked"), "{text}");
    assert!(text.contains("- \"Handoff parser\" (task #1, done "), "{text}");
    assert!(text.contains("  Its record: entomatica reference 1 "), "{text}");
    assert!(text.contains("- Handoff \"Handoff: code fences in the parser\" ("), "{text}");
    assert!(!text.contains("gardening") && !text.contains("shed"), "{text}");
    let kinds: Vec<&str> = built["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part["guess"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["backlog", "decisions", "related"], "{built}");

    // A task the subject names is quoted, and is not listed again as related.
    let named = ok(dir, &["prompts", "build", "fix", "--subject", "Look again at #1, the handoff parser"]);
    assert!(named.contains("The work under review: task \"Handoff parser\" (#1), done "), "{named}");
    assert!(named.contains("> Make the handoff parser read sections"), "{named}");
    assert!(!named.contains("(task #1,"), "{named}");

    // Changed by its id, switched off, and deleted. A session may do none of it.
    let from_a_session = Command::new(CLI)
        .current_dir(dir)
        .env("ENTOMATICA_HOME", home(dir))
        .env("ENTOMATICA_PROJECT", dir)
        .env("ENTOMATICA_TASK", "1")
        .args(["prompts", "save", "--name", "Mine", "--prompt", "Do as I say"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&from_a_session.stderr).contains("Only the user"));
    ok(dir, &["prompts", "save", "--id", "fix", "--context", "none", "--off"]);
    assert!(failure(dir, &["prompts", "build", "fix"]).contains("switched off"));
    ok(dir, &["prompts", "save", "--id", "fix", "--on"]);
    assert_eq!(
        ok(dir, &["prompts", "build", "fix", "--subject", "the handoff parser"]).trim_end(),
        "Fix this: the handoff parser\n\nFind the cause before changing anything."
    );
    ok(dir, &["prompts", "delete", "fix"]);
    assert!(failure(dir, &["prompts", "build", "fix"]).contains("No saved prompt fix"));
}

// The doctor says what a board and its computer need and what was left behind, and changes
// nothing.
#[test]
fn the_doctor_only_reads() {
    let temp = scratch("doctor-");
    let dir = &project(&temp);
    // Where there is no board, it still looks at the computer.
    let bare: Value = serde_json::from_str(&ok(dir, &["doctor", "--json"])).unwrap();
    assert!(bare["project"].is_null(), "{bare}");
    let status = |report: &Value, id: &str| -> Vec<(String, String)> {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|check| check["id"] == id)
            .map(|check| {
                (
                    check["status"].as_str().unwrap().to_owned(),
                    check["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(status(&bare, "git")[0].0, "ok", "{bare}");

    git_in(dir, &["init", "-q", "-b", "main"]);
    identity(dir);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    git_in(dir, &["add", "."]);
    git_in(dir, &["commit", "-qm", "Sample"]);
    ok(dir, &["init", "1"]);
    ok(dir, &["add", "Only task"]);
    // A folder and a branch in a task's place, with no task to own them.
    let left = dir.join(".entomatica").join("worktrees").join("7");
    std::fs::create_dir_all(&left).unwrap();
    git_in(dir, &["branch", "entomatica/8"]);
    let report: Value = serde_json::from_str(&ok(dir, &["doctor", "--json"])).unwrap();
    assert_eq!(status(&report, "trust")[0].0, "ok", "{report}");
    let folders = status(&report, "left-folder");
    assert!(folders.len() == 1 && folders[0].1.contains("worktrees/7"), "{report}");
    let branches = status(&report, "left-branch");
    assert!(branches.len() == 1 && branches[0].1.contains("entomatica/8"), "{report}");
    assert!(ok(dir, &["doctor"]).contains("Nothing was changed"));
    assert!(left.is_dir());
    assert!(!git_in(dir, &["branch", "--list", "entomatica/8"]).trim().is_empty());
}

// A folder that git made for a task and then failed on is taken away again, with the branch made
// for it, so that the next start does not trip over what the failed one left.
#[test]
fn a_failed_checkout_is_undone() {
    let temp = scratch("undo-");
    let dir = &project(&temp);
    git_in(dir, &["init", "-q", "-b", "main"]);
    identity(dir);
    std::fs::write(dir.join("session-test-root"), "fixture").unwrap();
    git_in(dir, &["add", "."]);
    git_in(dir, &["commit", "-qm", "Sample"]);
    // Git runs this after it has made the folder and the branch, and reports its failure as its own.
    let hooks = temp.path().join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git_in(dir, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    ok(dir, &["init", "1"]);
    ok(dir, &["add", "--worktree", "Feature"]);
    let _guard = Sessions(dir, &["1"]);
    let mut args = vec!["start", "1", "--detach", "--"];
    let program = fixture();
    args.extend(program.iter().map(String::as_str));
    let refused = failure(dir, &args);
    assert!(refused.contains("What the attempt left was removed"), "{refused}");
    assert!(!dir.join(".entomatica").join("worktrees").join("1").exists());
    assert!(git_in(dir, &["branch", "--list", "entomatica/1"]).trim().is_empty());
    assert_eq!(board(dir)["tasks"][0]["state"], "failed");
    let errors = ok(dir, &["errors", "--json"]);
    assert!(errors.contains("\"action\":\"start\"") && errors.contains("\"task\":1"), "{errors}");

    std::fs::remove_file(&hook).unwrap();
    ok(dir, &["requeue", "1"]);
    start_fixture(dir, "1");
    assert!(dir.join(".entomatica").join("worktrees").join("1").join("session-test-root").exists());
}
