//! Polls Antigravity's conversation transcript on a background thread and reports events via
//! the shared hook pipeline without holding a board transaction while reading files.
use crate::{agy::{self, Event, Seen}, board::{Board, Step}, hooks::{self, Told}, util::time::now_i64};
use serde_json::{json, Value};
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{mpsc::{self, Receiver, RecvTimeoutError, Sender}, Arc, Mutex}, thread::{self, JoinHandle}, time::{Duration, Instant, SystemTime}};

const EVERY: Duration = Duration::from_millis(500);
const SETTLE: Duration = Duration::from_secs(5);
const REPLY_SETTLE: Duration = Duration::from_secs(2);
const OWN_AFTER: Duration = Duration::from_secs(20);
const MATCH_BACKOFF: Duration = Duration::from_secs(2);
const LATE_MATCH_BACKOFF: Duration = Duration::from_secs(10);
const LATEST: i64 = 120;
const EARLIEST: i64 = 2;
const READ: &str = "agy.read";

fn has_twins(db: &Board, id: u32, prompt: &str, since: i64) -> bool {
    let stripped = agy::strip_mode_prefix(prompt);
    db.twins(id, prompt, since).unwrap_or(true)
        || (stripped != prompt && db.twins(id, stripped, since).unwrap_or(true))
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let prefix = format!("{flag}=");
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        if let Some(v) = a.strip_prefix(&prefix) { return Some(v); }
        if a == flag { return iter.next().map(String::as_str); }
    }
    None
}

pub const MISSED: &str = "Antigravity's record of this session was not found, so the board cannot say what it is doing";
pub const DOUBLED: &str = "Two Antigravity records began with this task's prompt, so the board cannot tell which is its own";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubState { Unknown, Idle, Running, Waiting }
pub type Hub = Arc<Mutex<HubState>>;

pub struct Plan {
    root: PathBuf, way: Way, began: i64, folder: String,
    patient: bool, lead: Option<String>, hub: Option<Hub>,
    pid: Option<u32>, log_file: Option<PathBuf>,
}
enum Way { Resume { conversation: String, position: u64 }, Match { prompt: String }, Blind }

fn start_pos(db: &Board, id: u32, conv: &str) -> u64 {
    db.fact(id, READ).ok().flatten().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|k| k["conversation"].as_str() == Some(conv)).and_then(|k| k["position"].as_u64())
        .unwrap_or(0)
}

fn resume_pos(db: &Board, id: u32, root: &Path, conv: &str) -> u64 {
    db.fact(id, READ).ok().flatten().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|k| k["conversation"].as_str() == Some(conv)).and_then(|k| k["position"].as_u64())
        .or_else(|| Some(std::fs::metadata(agy::transcript(root, conv)?).ok()?.len())).unwrap_or(0)
}

fn resolve_panel_root(panel_root: PathBuf, cli_root: Option<PathBuf>, conv: &str) -> PathBuf {
    if agy::transcript(&panel_root, conv).is_some_and(|p| p.is_file()) {
        return panel_root;
    }
    if let Some(cli) = cli_root.filter(|r| agy::transcript(r, conv).is_some_and(|p| p.is_file())) {
        return cli;
    }
    panel_root
}

impl Plan {
    pub fn new(db: &Board, id: u32, args: &[String], folder: &Path) -> Option<Plan> {
        if db.provider(id).ok()? != "antigravity" { return None; }
        let root = agy::store()?;
        let way = if let Some(c) = arg_value(args, "--conversation") {
            Way::Resume { conversation: c.into(), position: resume_pos(db, id, &root, c) }
        } else if let Some(p) = arg_value(args, "--prompt-interactive").filter(|p| !p.trim().is_empty()) {
            Way::Match { prompt: p.into() }
        } else { Way::Blind };
        let log_file = arg_value(args, "--log-file").filter(|p| !p.trim().is_empty()).map(PathBuf::from);
        Some(Plan {
            root, way, began: now_i64(), folder: folder.to_string_lossy().into_owned(),
            patient: false, lead: None, hub: None, pid: None, log_file,
        })
    }

    pub fn with_pid(mut self, pid: u32) -> Self {
        self.pid = (pid > 0).then_some(pid);
        self
    }

    pub fn panel(db: &Board, id: u32, conv: &str, carried: bool, folder: &Path, lead: Option<String>, hub: Hub) -> Option<Plan> {
        let panel_root = agy::panel_store()?;
        agy::transcript(&panel_root, conv)?;
        let root = resolve_panel_root(panel_root, agy::store(), conv);
        let position = if carried { resume_pos(db, id, &root, conv) } else { 0 };
        Some(Plan {
            root, way: Way::Resume { conversation: conv.into(), position }, began: now_i64(),
            folder: folder.to_string_lossy().into_owned(), patient: true,
            lead: lead.filter(|l| !l.trim().is_empty()), hub: Some(hub), pid: None, log_file: None,
        })
    }

    pub fn follow(self, project: &Path, id: u32, attempt: u32) -> Follower {
        let (stop, stopped) = mpsc::channel();
        let project = project.to_path_buf();
        let thread = thread::spawn(move || { if let Ok(db) = Board::open(&project) { follow(db, &self, id, attempt, &stopped); } });
        Follower { stop: Some(stop), thread: Some(thread) }
    }
}

pub struct Follower { stop: Option<Sender<()>>, thread: Option<JoinHandle<()>> }
impl Drop for Follower {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

enum State {
    Matching {
        prompt: Option<String>,
        first: Option<Instant>,
        last_scan: Option<Instant>,
        skip: HashMap<String, (Option<SystemTime>, u64)>,
        log_pids: HashMap<String, Option<u32>>,
        missed_noted: bool,
    },
    Following {
        conversation: String, position: u64, seen: Option<Seen>, quiet_since: Option<Instant>,
        followed_at: Instant, attach: bool, found: bool, unowned: Option<String>,
        patient: bool, missed_noted: bool,
    },
    Missing, Doubled, Done,
}

fn follow(mut db: Board, plan: &Plan, id: u32, attempt: u32, stopped: &Receiver<()>) {
    let mut state = match &plan.way {
        Way::Resume { conversation, position } => State::Following {
            conversation: conversation.clone(), position: *position, seen: None, quiet_since: None,
            followed_at: Instant::now(), attach: false, found: false, unowned: None,
            patient: plan.patient, missed_noted: false,
        },
        Way::Match { prompt } => State::Matching {
            prompt: Some(prompt.clone()), first: None, last_scan: None,
            skip: HashMap::new(), log_pids: HashMap::new(), missed_noted: false,
        },
        Way::Blind if plan.pid.is_some() || plan.log_file.is_some() => State::Matching {
            prompt: None, first: None, last_scan: None,
            skip: HashMap::new(), log_pids: HashMap::new(), missed_noted: false,
        },
        Way::Blind => State::Missing,
    };
    let watching = plan.hub.as_ref().and_then(|_| crate::procs::watch(&db, id, attempt, crate::procs::panel_server()?, true));
    loop {
        let last = !matches!(stopped.recv_timeout(EVERY), Err(RecvTimeoutError::Timeout));
        look(&mut db, plan, id, attempt, &mut state, last, watching.as_ref());
        if last { look(&mut db, plan, id, attempt, &mut state, true, watching.as_ref()); return; }
    }
}

fn look(db: &mut Board, plan: &Plan, id: u32, attempt: u32, state: &mut State, last: bool, watching: Option<&crate::procs::Watching>) {
    let now = now_i64();
    let past_latest = now > plan.began + LATEST;
    let late = last || past_latest;
    if let State::Matching { prompt, first, last_scan, skip, log_pids, missed_noted } = state {
        let past_initial = now > plan.began + 5;
        let backoff = if past_latest { LATE_MATCH_BACKOFF } else { MATCH_BACKOFF };
        let scan_due = last || first.is_some() || !past_initial || last_scan.is_none_or(|at| at.elapsed() >= backoff);
        if !scan_due { return; }
        *last_scan = Some(Instant::now());
        if let Some(conv) = exact_log_conversation(db, plan, log_pids) {
            *state = State::Following {
                position: start_pos(db, id, &conv),
                conversation: conv, seen: None, quiet_since: None,
                followed_at: Instant::now(), attach: true, found: false, unowned: None,
                patient: true, missed_noted: *missed_noted,
            };
        } else if let Some(prompt) = prompt.clone() {
            let to = now.max(plan.began + LATEST) + EARLIEST;
            let found = candidates(db, plan, &prompt, to, skip);
            if !found.is_empty() { first.get_or_insert_with(Instant::now); }
            let settled = last || first.is_some_and(|at| at.elapsed() >= SETTLE);
            if settled {
                let twins = has_twins(db, id, &prompt, plan.began - LATEST);
                *state = match (found.as_slice(), twins) {
                    ([only], false) => State::Following {
                        position: start_pos(db, id, only),
                        conversation: only.clone(), seen: None, quiet_since: None,
                        followed_at: Instant::now(), attach: late, found: false,
                        unowned: (!late).then(|| prompt.clone()),
                        patient: plan.patient || *missed_noted, missed_noted: *missed_noted,
                    },
                    ([_, _, ..], false) => State::Doubled,
                    _ => if *missed_noted { State::Done } else { State::Missing },
                };
            } else if past_latest && !*missed_noted
                && db.stepped(id, attempt, &Step { text: MISSED.into(), fold: None }).is_ok()
            {
                *missed_noted = true;
            }
        } else if last {
            *state = if *missed_noted { State::Done } else { State::Missing };
        } else if past_latest && !*missed_noted
            && db.stepped(id, attempt, &Step { text: MISSED.into(), fold: None }).is_ok()
        {
            *missed_noted = true;
        }
    }
    if let State::Following { conversation, followed_at, attach, unowned, .. } = state {
        let own_due = late || followed_at.elapsed() >= OWN_AFTER;
        if let Some(prompt) = unowned.take_if(|_| own_due) {
            let exact_ok = (plan.pid.is_some() || plan.log_file.is_some()) && {
                let mut tmp = HashMap::new();
                exact_log_conversation(db, plan, &mut tmp).as_deref() == Some(conversation.as_str())
            };
            if exact_ok {
                *attach = true;
            } else {
                let mut skip = HashMap::new();
                let to = now.max(plan.began + LATEST) + EARLIEST;
                let found = candidates(db, plan, &prompt, to, &mut skip);
                let twins = has_twins(db, id, &prompt, plan.began - LATEST);
                if found.len() == 1 && found[0] == *conversation && !twins {
                    *attach = true;
                } else if twins || found.len() > 1 || (!found.is_empty() && found[0] != *conversation) {
                    *state = State::Doubled;
                } else {
                    // Empty candidates at OWN_AFTER (e.g. rewritten head or transient claim):
                    // keep following so turn completion still lands instead of freezing `working`.
                    *attach = false;
                }
            }
        }
    }
    if let State::Following { conversation, position, seen, quiet_since, attach, found, patient, missed_noted, .. } = state {
        let quiet_ready = quiet_since.is_some_and(|at| at.elapsed() >= REPLY_SETTLE);
        let Some(read) = agy::read_settled(&plan.root, conversation, *position, *seen, quiet_ready, last) else {
            if !*found && (last || (past_latest && !*patient)) {
                *state = if *missed_noted { State::Done } else { State::Missing };
                missing(db, id, attempt, state);
            }
            return;
        };
        if *seen != Some(read.seen) { *quiet_since = Some(Instant::now()); }
        (*found, *seen) = (true, Some(read.seen));
        if read.events.is_empty() && read.position == *position && !*attach { return; }
        let mut told_items: Vec<(&'static str, Told)> = read.events.iter().map(|ev| match (ev, plan.lead.as_deref()) {
            (Event::Prompt(p), Some(lead)) => {
                let (pn, ln) = (p.replace("\r\n", "\n"), lead.replace("\r\n", "\n"));
                match pn.trim_start().strip_prefix(ln.trim()) {
                    Some(own) => report(&Event::Prompt(own.trim_start().into()), &plan.folder),
                    None => report(ev, &plan.folder),
                }
            }
            _ => report(ev, &plan.folder),
        }).collect();
        let guard = plan.hub.as_ref().map(|h| h.lock().unwrap_or_else(|e| e.into_inner()));
        if guard.as_deref().is_some_and(|s| matches!(s, HubState::Running | HubState::Waiting)) {
            for (_, item) in &mut told_items { item.attention = None; }
        }
        let reports: Vec<_> = told_items.iter().map(|(_, item)| item.hooked()).collect();
        let at = json!({ "conversation": conversation, "position": read.position }).to_string();
        let polled = db.polled(id, attempt, &reports, (READ, &at), attach.then_some(conversation.as_str()));
        drop(guard);
        match polled {
            Ok(true) => {
                (*position, *attach) = (read.position, false);
                if let Some(w) = watching {
                    for ev in &read.events { if let Event::Tool { input, .. } = ev { if let Some(c) = input["command"].as_str() { w.asked(c); } } }
                }
                for (name, item) in &told_items {
                    let _ = hooks::after_ingested(db, "antigravity", id, name, item);
                }
            }
            Ok(false) if *attach => {
                let still_live_unattached = !last
                    && db.task_readonly(id).is_ok_and(|t| matches!(t.state.as_str(), "starting" | "running") && t.session.is_empty());
                if still_live_unattached {
                    let claimed = db.sessions().unwrap_or_default();
                    if claimed.contains(conversation) {
                        *state = State::Matching {
                            prompt: None, first: None, last_scan: None,
                            skip: HashMap::new(), log_pids: HashMap::new(), missed_noted: *missed_noted,
                        };
                    } else {
                        *attach = false;
                    }
                } else {
                    *state = if *missed_noted { State::Done } else { State::Missing };
                }
            }
            _ => {}
        }
    }
    missing(db, id, attempt, state);
}

fn exact_log_conversation(db: &Board, plan: &Plan, log_pids: &mut HashMap<String, Option<u32>>) -> Option<String> {
    let conv = plan.log_file.as_deref()
        .and_then(agy::conversation_from_log_file)
        .or_else(|| plan.pid.and_then(|pid| agy::conversation_for_pid(&plan.root, pid, plan.began - EARLIEST, log_pids)))?;
    let claimed = db.sessions().unwrap_or_default();
    (!claimed.contains(&conv)).then_some(conv)
}

fn candidates(
    db: &Board, plan: &Plan, prompt: &str, to: i64, skip: &mut HashMap<String, (Option<SystemTime>, u64)>,
) -> Vec<String> {
    let claimed = db.sessions().unwrap_or_default();
    let from = plan.began - EARLIEST;
    let mut found: Vec<String> = agy::begun_cached(&plan.root, prompt, from, to, skip)
        .into_iter().filter(|c| !claimed.contains(c)).collect();
    if found.is_empty() {
        found = agy::begun_from_summaries(&plan.root, prompt, Path::new(&plan.folder), from, to)
            .into_iter().filter(|c| !claimed.contains(c)).collect();
    }
    found
}

fn missing(db: &mut Board, id: u32, attempt: u32, state: &mut State) {
    let text = match state { State::Missing => MISSED, State::Doubled => DOUBLED, _ => return };
    if db.stepped(id, attempt, &Step { text: text.into(), fold: None }).is_ok() { *state = State::Done; }
}

pub(crate) fn report(event: &Event, folder: &str) -> (&'static str, Told) {
    let (name, said) = match event {
        Event::Prompt(prompt) => ("UserPromptSubmit", json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt })),
        Event::Tool { name, input } => ("PostToolUse", json!({ "hook_event_name": "PostToolUse", "tool_name": name, "tool_input": input, "cwd": folder })),
        Event::Waiting(tool) => ("PermissionRequest", json!({ "hook_event_name": "PermissionRequest", "tool_name": tool })),
        Event::Error(error) => ("StopFailure", json!({ "hook_event_name": "StopFailure", "error": error })),
        Event::Ended(reply) => ("Stop", json!({ "hook_event_name": "Stop", "last_assistant_message": reply })),
    };
    let mut told = hooks::told("antigravity", &said);
    (told.turn, told.stop, told.session) = (None, false, None);
    told.note = if let Some(prefix) = told.note.strip_suffix('}').filter(|p| !p.contains("\"read\"")) {
        if prefix.trim_end().ends_with('{') { "{\"read\":true}".to_owned() } else { format!("{prefix},\"read\":true}}") }
    } else {
        let mut note: Value = serde_json::from_str(&told.note).unwrap_or_else(|_| json!({}));
        note["read"] = json!(true);
        note.to_string()
    };
    (name, told)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;

    fn test_board_with_task(prompt: &str) -> (tempfile::TempDir, Board, u32, u32, crate::board::Claim) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Board::init(&root, 4).unwrap();
        let mut db = Board::open(&root).unwrap();
        let fields = Fields {
            provider: Some("antigravity".into()),
            prompt: Some(prompt.into()),
            ..Fields::default()
        };
        let id = db.add(Some("Sample task"), true, false, &fields).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let attempt = claim.attempt;
        db.running(&claim, 2222, true).unwrap();
        (dir, db, id, attempt, claim)
    }

    fn missed_count(db: &Board, id: u32) -> usize {
        db.detail(id, true).unwrap()["timeline"]
            .as_array().unwrap().iter()
            .filter(|s| s["text"].as_str() == Some(MISSED))
            .count()
    }

    #[test]
    fn late_matching_notes_missed_once_then_still_attaches_when_session_appears() {
        let (dir, mut db, id, attempt, _claim) = test_board_with_task("Fix button layout");
        let store = tempfile::tempdir().unwrap();
        let plan = Plan {
            root: store.path().to_path_buf(),
            way: Way::Match { prompt: "Fix button layout".into() },
            began: now_i64() - LATEST - 10,
            folder: dir.path().to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
            pid: Some(2222),
            log_file: None,
        };
        let mut state = State::Matching {
            prompt: Some("Fix button layout".into()),
            first: None,
            last_scan: None,
            skip: HashMap::new(),
            log_pids: HashMap::new(),
            missed_noted: false,
        };

        // Past LATEST with nothing found yet: logs MISSED once, stays in Matching.
        look(&mut db, &plan, id, attempt, &mut state, false, None);
        assert!(matches!(state, State::Matching { missed_noted: true, .. }));
        assert_eq!(missed_count(&db, id), 1);

        // Now agy creates the log + transcript after a late retry (even with "retry" on line 1).
        let conv = "11111111-1111-4111-8111-111111111111";
        let log_dir = store.path().join("log");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(
            log_dir.join("cli-20260101_100010.log"),
            format!(
                "I0101 10:00:10.000 10 server.go:100] Starting language server process with pid 2222\n\
                 I0101 10:00:11.000 10 server.go:200] Created conversation {conv} (backend=UNSPECIFIED)\n"
            ),
        ).unwrap();
        let tr = agy::transcript(store.path(), conv).unwrap();
        std::fs::create_dir_all(tr.parent().unwrap()).unwrap();
        std::fs::write(
            &tr,
            format!(
                "{}\n{}\n",
                json!({ "step_index": 2, "type": "USER_INPUT", "status": "DONE", "content": "<USER_REQUEST>\nretry\n</USER_REQUEST>" }),
                json!({ "step_index": 3, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Updated button layout." }),
            ),
        ).unwrap();

        // Advance past slow backoff and poll again -> attaches and follows!
        if let State::Matching { last_scan, .. } = &mut state { *last_scan = None; }
        look(&mut db, &plan, id, attempt, &mut state, false, None);
        assert!(matches!(state, State::Following { ref conversation, found: true, .. } if conversation == conv));
        assert_eq!(db.task(id).unwrap().session, conv);
        assert_eq!(missed_count(&db, id), 1);
    }

    #[test]
    fn late_unmatched_exit_does_not_duplicate_missed_timeline_entry() {
        let (dir, mut db, id, attempt, _claim) = test_board_with_task("Never recorded");
        let store = tempfile::tempdir().unwrap();
        let plan = Plan {
            root: store.path().to_path_buf(),
            way: Way::Match { prompt: "Never recorded".into() },
            began: now_i64() - LATEST - 10,
            folder: dir.path().to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
            pid: Some(2222),
            log_file: None,
        };
        let mut state = State::Matching {
            prompt: Some("Never recorded".into()),
            first: None,
            last_scan: None,
            skip: HashMap::new(),
            log_pids: HashMap::new(),
            missed_noted: false,
        };
        look(&mut db, &plan, id, attempt, &mut state, false, None);
        look(&mut db, &plan, id, attempt, &mut state, true, None);
        assert_eq!(missed_count(&db, id), 1);
        assert!(matches!(state, State::Done));
    }

    #[test]
    fn blank_start_with_pid_still_matches_via_cli_log() {
        let (dir, mut db, id, attempt, _claim) = test_board_with_task("");
        let store = tempfile::tempdir().unwrap();
        let conv = "22222222-2222-4222-8222-222222222222";
        let log_dir = store.path().join("log");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(
            log_dir.join("cli-20260101_100020.log"),
            format!(
                "I0101 10:00:20.000 10 server.go:100] Starting language server process with pid 3333\n\
                 I0101 10:00:21.000 10 server.go:200] Created conversation {conv} (backend=UNSPECIFIED)\n"
            ),
        ).unwrap();
        let tr = agy::transcript(store.path(), conv).unwrap();
        std::fs::create_dir_all(tr.parent().unwrap()).unwrap();
        std::fs::write(
            &tr,
            format!("{}\n", json!({ "step_index": 0, "type": "USER_INPUT", "status": "DONE", "content": "Hello" })),
        ).unwrap();
        let plan = Plan {
            root: store.path().to_path_buf(),
            way: Way::Blind,
            began: now_i64(),
            folder: dir.path().to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
            pid: Some(3333),
            log_file: None,
        };
        let mut state = State::Matching {
            prompt: None,
            first: None,
            last_scan: None,
            skip: HashMap::new(),
            log_pids: HashMap::new(),
            missed_noted: false,
        };
        look(&mut db, &plan, id, attempt, &mut state, false, None);
        assert!(matches!(state, State::Following { ref conversation, found: true, .. } if conversation == conv));
        assert_eq!(db.task(id).unwrap().session, conv);
    }

    #[test]
    fn resolve_panel_root_prefers_panel_then_cli_then_panel() {
        let tmp = tempfile::tempdir().unwrap();
        let panel = tmp.path().join("antigravity");
        let cli = tmp.path().join("antigravity-cli");
        let touch_transcript = |root: &Path, conv: &str| {
            let path = agy::transcript(root, conv).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}\n").unwrap();
        };
        // Neither has transcript -> stays on panel root.
        assert_eq!(resolve_panel_root(panel.clone(), Some(cli.clone()), "conv-none"), panel);
        // Only CLI store has transcript -> falls back to CLI store.
        touch_transcript(&cli, "conv-cli");
        assert_eq!(resolve_panel_root(panel.clone(), Some(cli.clone()), "conv-cli"), cli);
        // Both have transcript -> prefers panel store.
        touch_transcript(&panel, "conv-both");
        touch_transcript(&cli, "conv-both");
        assert_eq!(resolve_panel_root(panel.clone(), Some(cli.clone()), "conv-both"), panel);
    }

    #[test]
    fn own_after_empty_candidates_keeps_following_without_doubled() {
        let (dir, mut db, id, attempt, _claim) = test_board_with_task("Summarize release notes");
        let store = tempfile::tempdir().unwrap();
        let conv = "33333333-3333-4333-8333-333333333333";
        let tr = agy::transcript(store.path(), conv).unwrap();
        std::fs::create_dir_all(tr.parent().unwrap()).unwrap();
        // Line 0 does not match the prompt so candidates() returns empty at OWN_AFTER.
        std::fs::write(
            &tr,
            format!(
                "{}\n{}\n",
                json!({ "step_index": 0, "type": "USER_INPUT", "status": "DONE", "content": "<USER_REQUEST>\nrewritten\n</USER_REQUEST>" }),
                json!({ "step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Summary output." }),
            ),
        ).unwrap();
        let plan = Plan {
            root: store.path().to_path_buf(),
            way: Way::Match { prompt: "Summarize release notes".into() },
            began: now_i64(),
            folder: dir.path().to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
            pid: None,
            log_file: None,
        };
        let mut state = State::Following {
            conversation: conv.into(),
            position: 0,
            seen: None,
            quiet_since: Some(Instant::now() - REPLY_SETTLE - Duration::from_secs(1)),
            followed_at: Instant::now() - OWN_AFTER - Duration::from_secs(1),
            attach: false,
            found: true,
            unowned: Some("Summarize release notes".into()),
            patient: false,
            missed_noted: false,
        };
        look(&mut db, &plan, id, attempt, &mut state, true, None);
        assert!(matches!(state, State::Following { attach: false, .. }), "must stay Following without Doubled");
        let t = db.task(id).unwrap();
        assert_eq!(t.attention, "idle", "turn completion must still land");
        let timeline = db.detail(id, true).unwrap()["timeline"].as_array().cloned().unwrap_or_default();
        assert!(!timeline.iter().any(|s| s["text"].as_str() == Some(DOUBLED)));
    }

    #[test]
    fn own_after_confirms_via_exact_log_pid() {
        let (dir, mut db, id, attempt, _claim) = test_board_with_task("Confirm via pid");
        let store = tempfile::tempdir().unwrap();
        let conv = "44444444-4444-4444-8444-444444444444";
        let log_dir = store.path().join("log");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(
            log_dir.join("cli-20260101_100030.log"),
            format!(
                "I0101 10:00:30.000 10 server.go:100] Starting language server process with pid 4444\n\
                 I0101 10:00:31.000 10 server.go:200] Created conversation {conv} (backend=UNSPECIFIED)\n"
            ),
        ).unwrap();
        let tr = agy::transcript(store.path(), conv).unwrap();
        std::fs::create_dir_all(tr.parent().unwrap()).unwrap();
        std::fs::write(
            &tr,
            format!("{}\n", json!({ "step_index": 0, "type": "USER_INPUT", "status": "DONE", "content": "<USER_REQUEST>\nrewritten\n</USER_REQUEST>" })),
        ).unwrap();
        let plan = Plan {
            root: store.path().to_path_buf(),
            way: Way::Match { prompt: "Confirm via pid".into() },
            began: now_i64(),
            folder: dir.path().to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
            pid: Some(4444),
            log_file: None,
        };
        let mut state = State::Following {
            conversation: conv.into(),
            position: 0,
            seen: None,
            quiet_since: None,
            followed_at: Instant::now() - OWN_AFTER - Duration::from_secs(1),
            attach: false,
            found: true,
            unowned: Some("Confirm via pid".into()),
            patient: false,
            missed_noted: false,
        };
        look(&mut db, &plan, id, attempt, &mut state, false, None);
        assert!(matches!(state, State::Following { attach: false, .. }));
        assert_eq!(db.task(id).unwrap().session, conv);
    }
}
