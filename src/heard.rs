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
const LATEST: i64 = 120;
const EARLIEST: i64 = 2;
const READ: &str = "agy.read";

fn strip_mode_prefix(prompt: &str) -> &str {
    let mut rest = prompt.trim_start();
    while rest.starts_with('/') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let cmd = &rest[..end];
        if !cmd.eq_ignore_ascii_case("/goal") && !cmd.eq_ignore_ascii_case("/swarm") { break; }
        rest = rest[end..].trim_start();
    }
    rest
}

fn has_twins(db: &Board, id: u32, prompt: &str, since: i64) -> bool {
    let stripped = strip_mode_prefix(prompt);
    db.twins(id, prompt, since).unwrap_or(true)
        || (stripped != prompt && db.twins(id, stripped, since).unwrap_or(true))
}

pub const MISSED: &str = "Antigravity's record of this session was not found, so the board cannot say what it is doing";
pub const DOUBLED: &str = "Two Antigravity records began with this task's prompt, so the board cannot tell which is its own";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubState { Unknown, Idle, Running, Waiting }
pub type Hub = Arc<Mutex<HubState>>;

pub struct Plan {
    root: PathBuf, way: Way, began: i64, folder: String,
    patient: bool, lead: Option<String>, hub: Option<Hub>,
}
enum Way { Resume { conversation: String, position: u64 }, Match { prompt: String }, Blind }

fn resume_pos(db: &Board, id: u32, root: &Path, conv: &str) -> u64 {
    db.fact(id, READ).ok().flatten().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|k| k["conversation"].as_str() == Some(conv)).and_then(|k| k["position"].as_u64())
        .or_else(|| Some(std::fs::metadata(agy::transcript(root, conv)?).ok()?.len())).unwrap_or(0)
}

impl Plan {
    pub fn new(db: &Board, id: u32, args: &[String], folder: &Path) -> Option<Plan> {
        if db.provider(id).ok()? != "antigravity" { return None; }
        let root = agy::store()?;
        let given = |f: &str| args.iter().find_map(|a| a.strip_prefix(f));
        let way = if let Some(c) = given("--conversation=") {
            Way::Resume { conversation: c.into(), position: resume_pos(db, id, &root, c) }
        } else if let Some(p) = given("--prompt-interactive=").filter(|p| !p.trim().is_empty()) {
            Way::Match { prompt: p.into() }
        } else { Way::Blind };
        Some(Plan { root, way, began: now_i64(), folder: folder.to_string_lossy().into_owned(), patient: false, lead: None, hub: None })
    }

    pub fn panel(db: &Board, id: u32, conv: &str, carried: bool, folder: &Path, lead: Option<String>, hub: Hub) -> Option<Plan> {
        let root = agy::panel_store()?;
        agy::transcript(&root, conv)?;
        let position = if carried { resume_pos(db, id, &root, conv) } else { 0 };
        Some(Plan {
            root, way: Way::Resume { conversation: conv.into(), position }, began: now_i64(),
            folder: folder.to_string_lossy().into_owned(), patient: true,
            lead: lead.filter(|l| !l.trim().is_empty()), hub: Some(hub),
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
    Matching { prompt: String, first: Option<Instant>, last_scan: Option<Instant>, skip: HashMap<String, (Option<SystemTime>, u64)> },
    Following {
        conversation: String, position: u64, seen: Option<Seen>, quiet_since: Option<Instant>,
        followed_at: Instant, attach: bool, found: bool, unowned: Option<String>,
    },
    Missing, Doubled, Done,
}

fn follow(mut db: Board, plan: &Plan, id: u32, attempt: u32, stopped: &Receiver<()>) {
    let mut state = match &plan.way {
        Way::Resume { conversation, position } => State::Following {
            conversation: conversation.clone(), position: *position, seen: None, quiet_since: None,
            followed_at: Instant::now(), attach: false, found: false, unowned: None,
        },
        Way::Match { prompt } => State::Matching { prompt: prompt.clone(), first: None, last_scan: None, skip: HashMap::new() },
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
    let late = last || now_i64() > plan.began + LATEST;
    if let State::Matching { prompt, first, last_scan, skip } = state {
        let past_initial = now_i64() > plan.began + 5;
        let scan_due = late || first.is_some() || !past_initial || last_scan.is_none_or(|at| at.elapsed() >= MATCH_BACKOFF);
        if !scan_due { return; }
        *last_scan = Some(Instant::now());
        let found = candidates(db, plan, prompt, skip);
        if !found.is_empty() { first.get_or_insert_with(Instant::now); }
        if !late && !first.is_some_and(|at| at.elapsed() >= SETTLE) { return; }
        let twins = has_twins(db, id, prompt, plan.began - LATEST);
        *state = match (found.as_slice(), twins) {
            ([only], false) => State::Following {
                conversation: only.clone(), position: 0, seen: None, quiet_since: None,
                followed_at: Instant::now(), attach: late, found: true, unowned: (!late).then(|| prompt.clone()),
            },
            ([_, _, ..], false) => State::Doubled,
            _ => State::Missing,
        };
    }
    if let State::Following { conversation, followed_at, attach, unowned, .. } = state {
        let own_due = late || followed_at.elapsed() >= OWN_AFTER;
        if let Some(prompt) = unowned.take_if(|_| own_due) {
            let mut skip = HashMap::new();
            let found = candidates(db, plan, &prompt, &mut skip);
            let twins = has_twins(db, id, &prompt, plan.began - LATEST);
            if found.len() == 1 && found[0] == *conversation && !twins { *attach = true; } else { *state = State::Doubled; }
        }
    }
    if let State::Following { conversation, position, seen, quiet_since, attach, found, .. } = state {
        let quiet_ready = quiet_since.is_some_and(|at| at.elapsed() >= REPLY_SETTLE);
        let Some(read) = agy::read_settled(&plan.root, conversation, *position, *seen, quiet_ready, last) else {
            if !*found && late && (!plan.patient || last) { *state = State::Missing; missing(db, id, attempt, state); }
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
            Ok(false) if *attach => *state = State::Missing,
            _ => {}
        }
    }
    missing(db, id, attempt, state);
}

fn candidates(db: &Board, plan: &Plan, prompt: &str, skip: &mut HashMap<String, (Option<SystemTime>, u64)>) -> Vec<String> {
    let claimed = db.sessions().unwrap_or_default();
    agy::begun_cached(&plan.root, prompt, plan.began - EARLIEST, plan.began + LATEST, skip)
        .into_iter().filter(|c| !claimed.contains(c)).collect()
}

fn missing(db: &mut Board, id: u32, attempt: u32, state: &mut State) {
    let text = match state { State::Missing => MISSED, State::Doubled => DOUBLED, _ => return };
    if db.stepped(id, attempt, &Step { text: text.into(), fold: None }).is_ok() { *state = State::Done; }
}

fn report(event: &Event, folder: &str) -> (&'static str, Told) {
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
