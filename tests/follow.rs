//! The feed a client keeps open: what it sends first, how soon a change reaches it, and that it
//! ends with its input. No providers, network or editor.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");
const SOON: Duration = Duration::from_secs(3);

struct Place {
    project: PathBuf,
    home: PathBuf,
}

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(scratch)
        .unwrap()
}

// The project and every folder of the user's are named outright, so that no command here can reach
// the board this test runs beside, or the sign-ins and readings of whoever runs it.
fn command(place: &Place, args: &[&str]) -> Command {
    let mut command = Command::new(CLI);
    command
        .current_dir(&place.project)
        .env("ENTOMATICA_HOME", &place.home)
        .env("ENTOMATICA_HORIZON_DIR", place.home.join("horizon"))
        .env("HOME", place.home.join("user"))
        .env("USERPROFILE", place.home.join("user"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("ENTOMATICA_PROJECT")
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .arg("--project")
        .arg(&place.project)
        .args(args);
    command
}

fn invoke(place: &Place, args: &[&str]) -> Output {
    command(place, args).stdin(Stdio::null()).output().unwrap()
}

fn ok(place: &Place, args: &[&str]) -> String {
    let out = invoke(place, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// A running feed. Dropping it, as a failed assertion does, ends the process.
struct Feed {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<(Instant, Value)>,
    // Lines passed over while looking for another, in the order they came.
    early: Vec<(Instant, Value)>,
}

impl Feed {
    fn start(place: &Place) -> Self {
        let mut child = command(place, &["follow"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        // Each line is timed as it arrives, so a delay is measured from the feed and not from
        // when the test got round to reading it.
        thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let value =
                    serde_json::from_str(&line).unwrap_or_else(|_| json!({ "unparsed": line }));
                if send.send((Instant::now(), value)).is_err() {
                    break;
                }
            }
        });
        Feed {
            input: child.stdin.take(),
            child,
            lines,
            early: Vec::new(),
        }
    }

    fn next(&mut self) -> Value {
        if !self.early.is_empty() {
            return self.early.remove(0).1;
        }
        self.lines
            .recv_timeout(SOON)
            .expect("The feed said nothing for 3 s")
            .1
    }

    // The first line of a type that passes the check, and when it arrived.
    fn find(&mut self, kind: &str, check: impl Fn(&Value) -> bool) -> (Instant, Value) {
        self.find_within(kind, check, SOON)
    }

    fn find_within(
        &mut self,
        kind: &str,
        check: impl Fn(&Value) -> bool,
        wait: Duration,
    ) -> (Instant, Value) {
        if let Some(i) = self
            .early
            .iter()
            .position(|(_, v)| v["type"] == kind && check(v))
        {
            return self.early.remove(i);
        }
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (at, value) = self.lines.recv_timeout(left).unwrap_or_else(|_| {
                let seen: Vec<_> = self.early.iter().map(|(_, v)| v).collect();
                panic!("No such {kind} line within {wait:?}. Passed over: {seen:?}")
            });
            if value["type"] == kind && check(&value) {
                return (at, value);
            }
            self.early.push((at, value));
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn millis(from: Instant, to: Instant) -> i128 {
    if to >= from {
        to.duration_since(from).as_millis() as i128
    } else {
        -(from.duration_since(to).as_millis() as i128)
    }
}

#[test]
fn only_acknowledged_boards_receive_incremental_changes() {
    use std::io::Write;
    let temp = scratch("follow-patches-");
    let place = Place { project: temp.path().join("project"), home: temp.path().join("home") };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    ok(&place, &["add", "One"]);
    ok(&place, &["add", "Two"]);
    let mut feed = Feed::start(&place);
    let (_, full) = feed.find("board", |_| true);
    let ack = |feed: &mut Feed, frame: &Value| {
        writeln!(feed.input.as_mut().unwrap(), "{}", json!({"type":"board_ack","revision":frame["revision"]})).unwrap();
    };
    ack(&mut feed, &full);
    ok(&place, &["rename", "2", "Changed"]);
    let (_, delta) = feed.find("board_patch", |_| true);
    assert_eq!(delta["base"], full["revision"]);
    assert_eq!(delta["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(delta["tasks"][0]["title"], "Changed");
    // No acknowledgement means the reader needs a self-contained snapshot.
    ok(&place, &["rename", "1", "Again"]);
    let (_, next) = feed.find("board", |m| m["board"]["tasks"][0]["title"] == "Again");
    assert_eq!(next["board"]["tasks"][1]["title"], "Changed");
    ack(&mut feed, &next);
    ok(&place, &["add", "Three"]);
    feed.find("board", |m| m["board"]["tasks"].as_array().unwrap().len() == 3);
    writeln!(feed.input.as_mut().unwrap(), "{}", json!({"type":"refresh"})).unwrap();
    feed.find("board", |_| true);
}

#[test]
fn accounts_survive_read_errors_and_identical_repair() {
    use std::io::Write;
    let temp = scratch("follow-accounts-");
    let place = Place { project: temp.path().join("project"), home: temp.path().join("home") };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    let path = place.home.join("accounts.json");
    let data = json!([{"name":"work","provider":"codex","dir":"example"}]).to_string();
    std::fs::write(&path, &data).unwrap();
    let mut feed = Feed::start(&place);
    let (_, first) = feed.find("accounts", |m| m["accounts"][0]["name"] == "work");
    std::fs::write(&path, "{").unwrap();
    writeln!(feed.input.as_mut().unwrap(), "{}", json!({"type":"wake"})).unwrap();
    let (_, failed) = feed.find("accounts", |m| m["error"].is_string());
    assert_eq!(failed["accounts"], first["accounts"]);
    let mut other = Feed::start(&place);
    other.find("accounts", |m| m["accounts"].is_null() && m["error"].is_string());
    std::fs::write(&path, data).unwrap();
    for f in [&mut feed, &mut other] {
        writeln!(f.input.as_mut().unwrap(), "{}", json!({"type":"wake"})).unwrap();
        f.find("accounts", |m| m == &first);
    }
}

#[test]
fn a_client_follows_the_board() {
    let temp = scratch("follow-");
    let place = Place {
        project: temp.path().join("project"),
        home: temp.path().join("home"),
    };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);

    let mut feed = Feed::start(&place);
    let hello = feed.next();
    assert_eq!(hello["type"], "hello", "{hello}");
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["command"], env!("CARGO_PKG_VERSION"));
    let board = feed.next();
    assert_eq!(board["type"], "board", "{board}");
    assert_eq!(board["trusted"], true);
    assert_eq!(board["board"]["tasks"], json!([]));
    feed.find("prefs", |v| v["prefs"] == json!({}));
    feed.find("look", |v| v["look"] == json!({}));
    feed.find("accounts", |v| v["accounts"] == json!([]));
    feed.find("limits", |v| v["limits"] == json!([]));

    let asked = Instant::now();
    ok(&place, &["add", "One"]);
    let returned = Instant::now();
    let (arrived, board) = feed.find("board", |v| {
        v["board"]["tasks"].as_array().is_some_and(|t| t.len() == 1)
    });
    let task = &board["board"]["tasks"][0];
    assert_eq!(task["title"], "One");
    assert_eq!(task["unread"], 0);
    println!(
        "The board line arrived {} ms after add returned ({} ms after add was run)",
        millis(returned, arrived),
        millis(asked, arrived)
    );
    feed.find("events", |v| {
        v["events"]
            .as_array()
            .is_some_and(|all| all.iter().any(|e| e["kind"] == "added"))
    });

    let look = json!({ "theme": "harbour-dark", "density": "compact" });
    let file = temp.path().join("look.json");
    std::fs::write(&file, look.to_string()).unwrap();
    ok(&place, &["look", "--set-file", file.to_str().unwrap()]);
    feed.find("look", |v| v["look"] == look);
    // One part of the board at a time, checked, with the rest of the look kept.
    ok(&place, &["look", "set", "card.age", "off", "open.subtasks", "collapsed"]);
    let parts = json!({ "card.age": false, "open.subtasks": "collapsed" });
    feed.find("look", |v| v["look"]["parts"] == parts && v["look"]["theme"] == look["theme"]);
    assert_eq!(ok(&place, &["look", "get", "card.age"]).trim(), "off");
    assert!(ok(&place, &["look", "parts"]).contains("*card.age"));
    for wrong in [&["look", "set", "card.age", "3"][..], &["look", "set", "card.aeg", "off"], &["look", "set", "card.age"]] {
        assert!(!invoke(&place, wrong).status.success(), "{wrong:?}");
    }
    // What decides whether the user sees the sessions at work is theirs to hide, by any way in.
    let session = |args: &[&str]| command(&place, args).env("ENTOMATICA_TASK", "1").stdin(Stdio::null()).output().unwrap();
    for refused in [&["look", "set", "open.subtasks", "hidden"][..], &["look", "unset", "open.subtasks"], &["look", "--reset"]] {
        let out = session(refused);
        assert!(String::from_utf8_lossy(&out.stderr).contains("Only the user sets open.subtasks"), "{refused:?}");
    }
    assert!(!session(&["look", "--set-file", file.to_str().unwrap()]).status.success());
    assert!(session(&["look", "unset", "card.age"]).status.success());
    ok(&place, &["look", "unset", "open.subtasks"]);
    feed.find("look", |v| v["look"] == look);

    ok(&place, &["pref", "ui.pins", "--value", "[1]"]);
    feed.find("prefs", |v| v["prefs"]["ui.pins"] == "[1]");
    assert!(
        !invoke(&place, &["pref", "board"]).status.success(),
        "The board's identity was readable as a preference"
    );

    drop(feed.input.take());
    let deadline = Instant::now() + SOON;
    let status = loop {
        if let Some(status) = feed.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "The feed was still running 3 s after its input closed"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success());
}

#[test]
fn a_feed_marks_its_board_as_open_until_it_ends() {
    let temp = scratch("window-");
    let place = Place {
        project: temp.path().join("project"),
        home: temp.path().join("home"),
    };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    let mut feed = Feed::start(&place);
    feed.find("board", |_| true);
    let lock = std::fs::File::open(place.project.join(".entomatica").join("window.lock")).unwrap();
    assert!(lock.try_lock().is_err(), "the feed holds the lock");
    // Dropping the feed kills its process, as a crashed window would.
    drop(feed);
    lock.try_lock().unwrap();
}

// A holder that has stopped answering holds up nothing else on the feed: the board still comes,
// and the screen is said to be gone. A task's details come when a client asks for them.
#[test]
fn a_silent_holder_does_not_stall_the_feed() {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, ListenerOptions};
    use std::io::Write;
    let temp = scratch("silent-");
    let place = Place {
        project: temp.path().join("project"),
        home: temp.path().join("home"),
    };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    ok(&place, &["add", "One"]);

    // A task that looks held, whose holder lets a caller in and then says nothing.
    let name = format!("entomatica-silent-{}.sock", std::process::id());
    let listener = ListenerOptions::new()
        .name(name.as_str().to_ns_name::<GenericNamespaced>().unwrap())
        .create_sync()
        .unwrap();
    thread::spawn(move || {
        let mut callers = Vec::new();
        while let Ok(caller) = listener.accept() {
            callers.push(caller);
        }
    });
    let db = rusqlite::Connection::open(
        place.project.join(".entomatica").join("board.sqlite3"),
    )
    .unwrap();
    db.execute("UPDATE tasks SET state='running',attempt=1 WHERE id=1", [])
        .unwrap();
    db.execute(
        "INSERT INTO endpoints(task,attempt,name,token) VALUES (1,1,?1,'none')",
        [&name],
    )
    .unwrap();
    drop(db);

    let mut feed = Feed::start(&place);
    feed.find("board", |_| true);
    let input = feed.input.as_mut().unwrap();
    writeln!(input, "{}", json!({ "type": "watch", "ids": [1], "lines": 10 })).unwrap();
    writeln!(input, "{}", json!({ "type": "detail", "ids": [1] })).unwrap();
    input.flush().unwrap();
    let (_, detail) = feed.find("detail", |v| v["id"] == 1);
    assert_eq!(detail["turns"], json!([]), "{detail}");
    // Asked again, as a rebuilt page does, the feed answers again.
    let input = feed.input.as_mut().unwrap();
    writeln!(input, "{}", json!({ "type": "detail", "ids": [1] })).unwrap();
    input.flush().unwrap();
    feed.find("detail", |v| v["id"] == 1);

    // The holder has been asked by now and is not answering.
    thread::sleep(Duration::from_millis(700));
    ok(&place, &["add", "Two"]);
    feed.find("board", |v| {
        v["board"]["tasks"].as_array().is_some_and(|t| t.len() == 2)
    });
    feed.find_within(
        "screen",
        |v| v["id"] == 1 && v["gone"] == true,
        Duration::from_secs(8),
    );
}

// Not everything a card shows moves the task's own time of change: the results of its checks and
// the reason a hold ended are kept beside it. An open card is told of those as well.
#[test]
fn an_open_card_is_told_of_what_leaves_the_tasks_time_alone() {
    use std::io::Write;
    let temp = scratch("detail-");
    let place = Place {
        project: temp.path().join("project"),
        home: temp.path().join("home"),
    };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    ok(&place, &["add", "One"]);
    let db = rusqlite::Connection::open(place.project.join(".entomatica").join("board.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET updated=unixepoch()-60 WHERE id=1", []).unwrap();

    let mut feed = Feed::start(&place);
    let input = feed.input.as_mut().unwrap();
    writeln!(input, "{}", json!({ "type": "detail", "ids": [1] })).unwrap();
    feed.find("detail", |v| v["id"] == 1 && v["results"].is_null());
    db.execute("INSERT INTO facts(task,key,value) VALUES (1,'checks.results','{\"passed\":true}')", []).unwrap();
    feed.find("detail", |v| v["id"] == 1 && v["results"]["passed"] == true);
}

#[test]
fn follow_detects_newly_created_updated_and_removed_swarm_without_db_write() {
    let temp = scratch("swarm-follow-");
    let place = Place {
        project: temp.path().join("project"),
        home: temp.path().join("home"),
    };
    std::fs::create_dir(&place.project).unwrap();
    ok(&place, &["init", "2"]);
    ok(&place, &["add", "--provider", "antigravity", "--place", "panel", "Swarm Host"]);

    let coord = "11111111-1111-4111-8111-111111111113";
    let worker = "22222222-2222-4222-8222-222222222224";
    let db = rusqlite::Connection::open(place.project.join(".entomatica").join("board.sqlite3")).unwrap();
    db.execute(
        "UPDATE tasks SET state='review',attempt=1,session=?1 WHERE id=1",
        [coord],
    ).unwrap();
    drop(db);

    let mut feed = Feed::start(&place);
    let (_, initial) = feed.find("board", |v| v["board"]["tasks"].as_array().is_some_and(|t| t.len() == 1));
    assert!(initial["board"]["tasks"][0].get("swarm").is_none());

    // Create a swarm on disk under the existing Antigravity task WITHOUT touching board.sqlite3.
    let store = place.home.join("user").join(".gemini").join("antigravity-cli");
    let coord_logs = store.join("brain").join(coord).join(".system_generated").join("logs");
    let worker_logs = store.join("brain").join(worker).join(".system_generated").join("logs");
    let swarm_dir = store.join("brain").join(coord).join(".system_generated").join("swarm");
    std::fs::create_dir_all(&coord_logs).unwrap();
    std::fs::create_dir_all(&worker_logs).unwrap();
    std::fs::create_dir_all(&swarm_dir).unwrap();
    std::fs::write(
        coord_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({ "type": "USER_INPUT", "source": "USER", "status": "DONE", "content": "Start swarm" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "tool_calls": [{ "name": "swarm_wait", "args": {} }] }),
            json!({ "type": "GENERIC", "source": "MODEL", "status": "DONE", "content": "Waiting for a message" }),
        ),
    ).unwrap();
    std::fs::write(
        worker_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({ "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "Go" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "tool_calls": [{ "name": "read_file", "args": { "Path": "\"src/lib.rs\"" } }] }),
        ),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("swarm.json"),
        json!({ "version": 1, "backend": "local", "swarm_id": coord, "created_at": "2026-12-29T00:00:00Z" }).to_string(),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("plan.json"),
        json!({ "goal": { "title": "Live watch", "line": "Detect without DB write" }, "tasks": { "alpha": "Inspect" } }).to_string(),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("board.jsonl"),
        format!("{}\n", json!({ "seq": 1, "agent": "coordinator", "kind": "brief", "text": "@alpha Inspect", "time": "2026-12-29 12:00:00" })),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("members.json"),
        json!({
            "title": "Live Swarm",
            "members": {
                "coordinator": { "conversation_id": coord, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "last_read_seq": 1 },
                "alpha": { "conversation_id": worker, "role": "worker", "phase": "RUNNING", "wake_mode": "working", "killed": false }
            }
        }).to_string(),
    ).unwrap();

    let wait = Duration::from_secs(6);
    let (_, sw_active) = feed.find_within("swarm", |v| v["id"] == 1 && v["swarm"]["state"] == "active", wait);
    assert_eq!(sw_active["swarm"]["counts"]["working"], 1, "{sw_active}");
    assert_eq!(sw_active["swarm"]["posts"].as_array().unwrap().len(), 1);
    let (_, b_active) = feed.find_within("board", |v| v["board"]["tasks"][0]["swarm"]["state"] == "active", wait);
    assert_eq!(b_active["board"]["tasks"][0]["group"], "review", "{b_active}");
    assert_eq!(b_active["board"]["tasks"][0]["running_via"], "agents", "{b_active}");
    assert_eq!(b_active["board"]["occupied"], 0);

    // Transition swarm to done on disk without touching board.sqlite3.
    std::fs::write(
        worker_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({ "type": "SYSTEM_MESSAGE", "source": "SYSTEM", "status": "DONE", "content": "Go" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "content": "All done." }),
        ),
    ).unwrap();
    std::fs::write(
        coord_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({ "type": "USER_INPUT", "source": "USER", "status": "DONE", "content": "Start swarm" }),
            json!({ "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE", "content": "Summary complete." }),
        ),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("board.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({ "seq": 1, "agent": "coordinator", "kind": "brief", "text": "@alpha Inspect", "time": "2026-12-29 12:00:00" }),
            json!({ "seq": 2, "agent": "alpha", "text": "@coordinator [done] inspected", "time": "2026-12-29 12:01:00" }),
            json!({ "seq": 3, "agent": "coordinator", "text": "[done] complete", "time": "2026-12-29 12:02:00" }),
        ),
    ).unwrap();
    std::fs::write(
        swarm_dir.join("members.json"),
        json!({
            "title": "Live Swarm",
            "members": {
                "coordinator": { "conversation_id": coord, "role": "coordinator", "phase": "RUNNING", "wake_mode": "mentions", "killed": false, "last_read_seq": 3 },
                "alpha": { "conversation_id": worker, "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false }
            }
        }).to_string(),
    ).unwrap();

    feed.find_within("swarm", |v| v["id"] == 1 && v["swarm"]["state"] == "done", wait);
    let (_, b_done) = feed.find_within("board", |v| v["board"]["tasks"][0]["swarm"]["state"] == "done", wait);
    assert_eq!(b_done["board"]["tasks"][0]["group"], "review", "{b_done}");

    // Remove swarm directory -> follow emits swarm: null and clears Task.swarm.
    std::fs::remove_dir_all(&swarm_dir).unwrap();
    feed.find_within("swarm", |v| v["id"] == 1 && v["swarm"].is_null(), wait);
    feed.find_within("board", |v| v["board"]["tasks"][0].get("swarm").is_none(), wait);
}
