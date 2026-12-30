//! `panel ID` for a Codex task: persistent owner of a conversation running in Codex's editor panel
//! (`openai.chatgpt` `chatgpt.conversationEditor`) via `entomatica-codex` (`src/relay.rs`).
//!
//! Behaviour follows `Board.startNow`, `codexPanelActivity`, and `openInCodex` in `src/board.ts`
//! (lines 9968-10030, 10560-10700, 11050-11080), `startPanel`, `openPanel`, and `interrupt` in
//! `tools/codex-panel-bridge.cjs`, and `seen` in `src/codexRelay.ts` (`r-spring/entomatical`
//! `development/entomatica` at `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL v3):
//! `thread/start`, `openai-codex://route/local/<thread>`, 30 s open wait before `turn/start`,
//! Goal mode (`codex.goal`, F195), and `turn/interrupt` on stop. Changes: new Rust owner on
//! shared `panel::RelayOwner`, never answering approvals/questions.
use crate::board::{Board, Claim, Step, Task};
use crate::hooks::{self, Told};
use crate::panel::{
    adopt_task, emit, emit_ready, existing_cwd, finalize_end, forward, opened_timeout, relay_prompt,
    request_id_key, spawn_panel_readers, stdout_out, validate_ticket, Heard, Out, PanelDriver,
    PanelEnd, RelayOwner, ANSWERED, EVERY,
};
use crate::session::checkout;
use crate::util::text::{json_str, json_str_any, quote_arg, truncate_chars};
use crate::{handoff, models, provider, relay, wire};
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::io;
use std::sync::mpsc::Receiver;
use std::time::Instant;

pub const EDITOR: &str = "chatgpt.conversationEditor";
pub const GOAL_FACT: &str = "codex.goal";
pub const NO_RELAY: &str = "Codex's panel in this window does not run through entomatica-codex";
pub const UNOPENED: &str = "Codex's panel did not open the conversation within 30 seconds, so its prompt was not sent";
pub const UNANSWERED: &str = "Codex did not confirm within 15 seconds that the turn was interrupted, so it may still be running in Codex's panel";
pub const RUNS_IN: &str = "Codex's own panel, in the editor window whose Codex runs through entomatica-codex";

pub fn one_sign_in(provider: &str, place: &str, account: &str) -> Result<()> {
    provider::one_sign_in(provider, place, account)
}

pub fn mode(permission: &str) -> String {
    match provider::codex_limits(permission) {
        Some((a, s, "auto_review")) => format!("Codex's panel starts the conversation with approval policy {a} and sandbox {s}. Codex's own reviewer answers the approvals it judges safe, and you answer the rest and its questions in the panel"),
        Some((a, s, _)) => format!("Codex's panel starts the conversation with approval policy {a} and sandbox {s}. Approvals and questions are answered by you in the panel"),
        None => "Codex's panel starts the conversation with its own approval and sandbox settings. Approvals and questions are answered by you in the panel".to_owned(),
    }
}

const WAIT_PROMPT_MAX: usize = 360;

fn inline_clean(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }

fn clip_wait_prompt(raw: &str) -> Option<String> {
    let clean = inline_clean(&handoff::redact(raw));
    if clean.is_empty() { return None; }
    Some(if clean.chars().count() <= WAIT_PROMPT_MAX { clean } else { truncate_chars(&clean, WAIT_PROMPT_MAX - 1, "…") })
}

fn format_command(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let clean = inline_clean(s);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(Value::as_str).map(|a| {
                let t = a.trim();
                if t.is_empty() || t.chars().any(char::is_whitespace) { quote_arg(t) } else { t.to_owned() }
            }).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => None,
    }
}

fn option_labels(v: Option<&Value>) -> Vec<String> {
    let Some(items) = v.and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in items {
        let label = item.as_str().map(inline_clean)
            .or_else(|| json_str_any(item, &["label", "name", "title", "value"]).map(inline_clean))
            .filter(|s| !s.is_empty());
        if let Some(l) = label { out.push(l); }
    }
    if out.len() > 6 {
        let extra = out.len() - 5;
        out.truncate(5);
        out.push(format!("+{extra} more"));
    }
    out
}

fn append_options(base: String, opts: &[String]) -> String {
    if opts.is_empty() { base } else { format!("{base} (Options: {})", opts.join(", ")) }
}

fn format_questions(params: &Value) -> Option<String> {
    let qs = params.get("questions").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for q in qs {
        let text = json_str_any(q, &["question", "prompt", "message", "header", "title"]).map(inline_clean).unwrap_or_default();
        let opts = option_labels(q.get("options").or_else(|| q.get("choices")));
        if !text.is_empty() { parts.push(append_options(text, &opts)); }
        else if !opts.is_empty() { parts.push(format!("Options: {}", opts.join(", "))); }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn format_file_changes(params: &Value) -> Option<String> {
    let map = params.get("fileChanges").or_else(|| params.get("file_changes")).and_then(Value::as_object)?;
    let mut keys: Vec<&str> = map.keys().map(String::as_str).filter(|k| !k.trim().is_empty()).collect();
    if keys.is_empty() { return None; }
    keys.sort_unstable();
    let total = keys.len();
    let shown: Vec<String> = keys.into_iter().take(4).map(inline_clean).collect();
    Some(if total > 4 { format!("{}, +{} more", shown.join(", "), total - 4) } else { shown.join(", ") })
}

fn format_permissions(perms: &Value) -> Option<String> {
    let obj = perms.as_object()?;
    let mut parts = Vec::new();
    if let Some(fs) = obj.get("fileSystem").and_then(Value::as_object) {
        let mut paths: Vec<String> = ["write", "read"].into_iter()
            .filter_map(|k| fs.get(k).and_then(Value::as_array))
            .flatten().filter_map(Value::as_str).map(inline_clean).filter(|s| !s.is_empty()).collect();
        if let Some(entries) = fs.get("entries").and_then(Value::as_array) {
            for e in entries {
                if let Some(p) = json_str_any(e, &["path", "root"]).map(inline_clean) { paths.push(p); }
            }
        }
        paths.dedup();
        if !paths.is_empty() {
            let shown: Vec<String> = paths.iter().take(3).cloned().collect();
            parts.push(format!("filesystem ({}{})", shown.join(", "), if paths.len() > 3 { ", …" } else { "" }));
        }
    }
    if perms.pointer("/network/enabled").and_then(Value::as_bool) == Some(true) { parts.push("network".to_owned()); }
    (!parts.is_empty()).then(|| parts.join(" + "))
}

fn codex_wait_prompt(method: &str, params: &Value) -> Option<String> {
    if let Some(qs) = format_questions(params) { return clip_wait_prompt(&qs); }
    if method == "mcpServer/elicitation/request" {
        let server = json_str_any(params, &["serverName", "server_name", "server"]).map(inline_clean);
        let msg = json_str_any(params, &["message", "prompt", "description", "question"]).map(inline_clean);
        let url = json_str(params, "url").map(inline_clean);
        let mut body = match (server, msg) {
            (Some(s), Some(m)) => if relay::contains_ascii_ci(&m, &s) { m } else { format!("{s}: {m}") },
            (None, Some(m)) => m,
            (Some(s), None) => if let Some(u) = &url { format!("{s}: {u}") } else { format!("MCP request from {s}") },
            (None, None) => url.clone()?,
        };
        if let Some(u) = url.filter(|u| !body.contains(u.as_str())) { body.push_str(&format!(" ({u})")); }
        return clip_wait_prompt(&body);
    }
    if matches!(method, "item/commandExecution/requestApproval" | "execCommandApproval") {
        let cmd = params.get("command").and_then(format_command)
            .or_else(|| params["commandActions"].as_array()?.iter().find_map(|a| a.get("command").and_then(format_command)))
            .or_else(|| params["parsedCmd"].as_array()?.iter().find_map(|a| a.get("cmd").or_else(|| a.get("command")).and_then(format_command)));
        let reason = json_str_any(params, &["reason", "description", "message"]).map(inline_clean);
        let host = params.pointer("/networkApprovalContext/host").and_then(Value::as_str).map(inline_clean).filter(|s| !s.is_empty());
        let text = match (cmd, host, reason) {
            (Some(c), _, Some(r)) if relay::contains_ascii_ci(&r, &c) => format!("Approve: {r}"),
            (Some(c), _, Some(r)) => format!("Approve command: {c} — {r}"),
            (Some(c), _, None) => format!("Approve command: {c}"),
            (None, Some(h), Some(r)) => format!("Approve network ({h}): {r}"),
            (None, Some(h), None) => format!("Approve network access to {h}"),
            (None, None, Some(r)) => format!("Approve: {r}"),
            (None, None, None) => return None,
        };
        return clip_wait_prompt(&text);
    }
    if matches!(method, "item/fileChange/requestApproval" | "applyPatchApproval") {
        let reason = json_str_any(params, &["reason", "description", "message"]).map(inline_clean);
        let files = format_file_changes(params);
        let root = json_str_any(params, &["grantRoot", "grant_root"]).map(inline_clean);
        let text = match (files, root, reason) {
            (Some(f), _, Some(r)) => format!("Approve edits ({f}): {r}"),
            (Some(f), _, None) => format!("Approve edits: {f}"),
            (None, Some(g), Some(r)) => format!("Approve write access ({g}): {r}"),
            (None, Some(g), None) => format!("Approve write access to {g}"),
            (None, None, Some(r)) => format!("Approve file change: {r}"),
            (None, None, None) => return None,
        };
        return clip_wait_prompt(&text);
    }
    if method == "item/permissions/requestApproval" {
        let reason = json_str_any(params, &["reason", "description", "message"]).map(inline_clean);
        let summary = params.get("permissions").and_then(format_permissions);
        let text = match (reason, summary) {
            (Some(r), _) => format!("Approve permissions: {r}"),
            (None, Some(s)) => format!("Approve permissions: {s}"),
            (None, None) => return None,
        };
        return clip_wait_prompt(&text);
    }
    let tool = json_str_any(params, &["toolName", "tool_name", "tool", "serverName", "server_name", "name"]).map(inline_clean);
    let cmd = params.get("command").and_then(format_command);
    let text = json_str_any(params, &["question", "prompt", "message", "description", "reason", "plan", "planContent", "title"]).map(inline_clean);
    let opts = option_labels(params.get("options").or_else(|| params.get("choices")).or_else(|| params.get("items")));
    let core = match (cmd, text) {
        (Some(c), Some(t)) if !relay::contains_ascii_ci(&t, &c) => format!("{c} — {t}"),
        (_, Some(t)) => t,
        (Some(c), None) => c,
        (None, None) => match tool.as_deref() {
            Some(t) if !opts.is_empty() => t.to_owned(),
            Some(t) if method.contains("Approval") => format!("Approve {t}"),
            _ if !opts.is_empty() => String::new(),
            _ => return None,
        },
    };
    let with_tool = match (tool.as_deref(), core.is_empty()) {
        (Some(t), false) if !relay::contains_ascii_ci(&core, t) => format!("{t}: {core}"),
        _ => core,
    };
    let final_text = if with_tool.is_empty() { format!("Options: {}", opts.join(", ")) } else { append_options(with_tool, &opts) };
    clip_wait_prompt(&final_text)
}

#[derive(Default)]
struct CodexDriver {
    thread: String, turn: Option<String>, spoken: bool,
    model: String, effort: String, permission: String,
    sending: Option<(String, String)>, starting: Option<(String, Instant)>,
    done: Option<String>, goal: Option<relay::GoalState>,
    open: Vec<String>, last_title: Option<String>,
}
type Owner<'a> = RelayOwner<'a, CodexDriver>;

impl CodexDriver {
    fn turn_start_params(&self, thread: &str, text: &str) -> Value {
        let mut params = Map::from_iter([
            ("threadId".into(), json!(thread)),
            ("input".into(), json!([{ "type": "text", "text": text }])),
        ]);
        if !self.model.is_empty() { params.insert("model".into(), json!(self.model)); }
        if !self.effort.is_empty() { params.insert("effort".into(), json!(self.effort)); }
        if let Some((a, s, r)) = provider::codex_limits(&self.permission) {
            params.extend([("approvalPolicy".into(), json!(a)), ("sandbox".into(), json!(s)), ("approvalsReviewer".into(), json!(r))]);
        }
        Value::Object(params)
    }
    fn apply_goal(owner: &mut Owner<'_>, goal: relay::GoalState) {
        if owner.driver.thread.is_empty() || goal.thread_id != owner.driver.thread || owner.driver.goal.as_ref() == Some(&goal) { return; }
        let changed = owner.driver.goal.as_ref().map(|g| g.status.as_str()) != Some(goal.status.as_str());
        let fact = goal.to_fact_json();
        owner.driver.goal = Some(goal.clone());
        let _ = owner.db.set_fact(owner.claim.id, GOAL_FACT, &fact.to_string());
        owner.emit(&json!({ "goal": fact }));
        if !owner.questions.is_empty() { return; }
        if owner.busy { if changed { owner.step_line(&goal.summary()); } } else { Self::goal_rest_attention(owner, &goal, changed); }
    }

    fn goal_rest_attention(owner: &mut Owner<'_>, goal: &relay::GoalState, stepped: bool) {
        if !owner.questions.is_empty() { return; }
        let attention = if goal.status == "active" { Some("working") } else if goal.needs_attention() { Some("asked") }
            else if goal.status == "complete" { Some("idle") } else { return };
        let summary = goal.summary();
        owner.record(&Told {
            attention, line: Some(summary.clone()), step: stepped.then_some(Step { text: summary, fold: None }),
            note: json!({ "event": "PanelGoal", "status": goal.status, "tokensUsed": goal.tokens_used,
                "timeUsedSeconds": goal.time_used_seconds, "tokenBudget": goal.token_budget, "panel": true }).to_string(),
            turn: None, stop: false, ..Told::default()
        });
    }

    fn clear_goal(owner: &mut Owner<'_>) {
        let had_mem = owner.driver.goal.take().is_some();
        let had_db = !had_mem && owner.db.fact(owner.claim.id, GOAL_FACT).ok().flatten().is_some_and(|r| !matches!(r.trim(), "" | "null"));
        if !had_mem && !had_db { return; }
        let _ = owner.db.set_fact(owner.claim.id, GOAL_FACT, "null");
        owner.emit(&json!({ "goal": Value::Null }));
        let line = "Goal mode cleared in Codex's panel".to_owned();
        if !owner.busy && owner.questions.is_empty() {
            owner.record(&Told {
                attention: Some("idle"), line: Some(line.clone()), step: Some(Step { text: line, fold: None }),
                note: json!({ "event": "PanelGoal", "status": Value::Null, "panel": true }).to_string(),
                turn: None, stop: false, ..Told::default()
            });
        } else { owner.step_line(&line); }
    }

    fn running(owner: &mut Owner<'_>, result: &Value) {
        if let Some(turn) = result["turn"]["id"].as_str().filter(|t| owner.driver.done.as_deref() != Some(*t)) {
            owner.driver.turn = Some(turn.to_owned());
            owner.busy = true;
        }
    }

    fn apply_title(owner: &mut Owner<'_>, raw: &str) {
        let Some(title) = hooks::fitting(raw) else { return };
        if owner.driver.last_title.as_deref() == Some(title.as_str()) { return; }
        if owner.db.named(owner.claim.id).unwrap_or(true) { return; }
        owner.driver.last_title = Some(title.clone());
        owner.record(&Told { title: Some(title), ..Told::default() });
    }

    fn record_transcript_path(owner: &Owner<'_>) {
        let id = owner.claim.id;
        if owner.db.fact(id, "transcript.path").ok().flatten().is_some_and(|s| !s.trim().is_empty()) {
            return;
        }
        if let Some((_, path)) = crate::agents::locate_transcript(owner.db, id) {
            let _ = owner.db.set_fact(id, "transcript.path", &path.to_string_lossy());
        }
    }

    fn sync_index_title(owner: &mut Owner<'_>) {
        if owner.driver.thread.is_empty() || owner.db.named(owner.claim.id).unwrap_or(true) { return; }
        let thread = owner.driver.thread.clone();
        if let Some(title) = hooks::codex_title(owner.db, owner.claim.id, "", &thread) {
            Self::apply_title(owner, &title);
        }
    }

    fn answered(owner: &mut Owner<'_>, id: &str, answer: std::result::Result<Value, String>) -> Option<PanelEnd> {
        let what = owner.asked.remove(id)?;
        if owner.driver.starting.as_ref().is_some_and(|(t, _)| t == id) { owner.driver.starting = None; }
        match what {
            "send" => {
                let (sent, text) = owner.driver.sending.take()?;
                if sent != id { owner.driver.sending = Some((sent, text)); return None; }
                match answer {
                    Ok(res) => { Self::running(owner, &res); owner.emit(&json!({ "sent": { "turn": res["turn"]["id"] } })); }
                    Err(why) => {
                        owner.announced = false;
                        owner.event(json!({ "hook_event_name": "Interrupt" }));
                        owner.emit(&json!({ "error": format!("Codex did not take the line: {why}") }));
                    }
                }
            }
            "interrupt" => if let Err(why) = answer {
                owner.interrupting = None;
                let msg = format!("Codex did not interrupt the turn: {why}");
                owner.step_line(&msg);
                return Some(PanelEnd::Stopped(msg, "stopped"));
            },
            "goal_get" | "goal_set" => match answer {
                Ok(res) => match relay::extract_goal_result(&owner.driver.thread, &res) {
                    Some(Some(g)) => Self::apply_goal(owner, g),
                    Some(None) => Self::clear_goal(owner),
                    None if what == "goal_set" => owner.emit(&json!({ "error": "Codex did not confirm this task's goal state", "about": what })),
                    None => {}
                },
                Err(why) => owner.emit(&json!({ "error": format!("Codex refused the goal request: {why}"), "about": what })),
            },
            _ => { owner.answers.insert(id.to_owned(), answer); }
        }
        None
    }
}

impl PanelDriver for CodexDriver {
    const PROVIDER: &'static str = "codex";
    const DISPLAY_NAME: &'static str = "Codex";
    const PANEL_NAME: &'static str = "Codex's panel";
    const SERVER_LABEL: &'static str = "Codex's server";
    const UNANSWERED: &'static str = UNANSWERED;
    const GONE_DEFAULT: &'static str = "Codex's panel no longer has the conversation";

    fn has_inflight(owner: &Owner<'_>) -> bool { owner.driver.starting.is_some() }
    fn on_asked(owner: &mut Owner<'_>, id: &str, method: &str) {
        if method == "turn/start" { owner.driver.starting = Some((id.to_owned(), Instant::now())); }
    }

    fn on_stop(owner: &mut Owner<'_>) -> Option<PanelEnd> {
        if let (true, Some(turn)) = (owner.busy, owner.driver.turn.clone()) {
            let thread = owner.driver.thread.clone();
            owner.ask("turn/interrupt", json!({ "threadId": thread, "turnId": turn }), "interrupt");
            owner.interrupting = Some(Instant::now());
            return None;
        }
        let starting = owner.driver.starting.as_ref().map(|(_, at)| at.elapsed());
        if starting.is_some_and(|s| s < ANSWERED) { return None; }
        Some(owner.stop_immediate(if owner.busy || starting.is_some() {
            "you asked with entomatica stop. Codex had not said which turn runs, so none could be interrupted: stop it in Codex's panel"
        } else {
            "you asked with entomatica stop. No turn was running, so nothing was interrupted"
        }))
    }

    fn on_window_send(owner: &mut Owner<'_>, text: &str) -> Option<PanelEnd> {
        if !owner.check_can_send(!owner.driver.thread.is_empty(), owner.driver.sending.is_some()) { return None; }
        let thread = owner.driver.thread.clone();
        let params = owner.driver.turn_start_params(&thread, text);
        let id = owner.ask("turn/start", params, "send");
        if let Some(Err(why)) = owner.answers.remove(&id) { owner.emit(&json!({ "error": format!("Nothing was sent: {why}") })); return None; }
        owner.driver.sending = Some((id, text.to_owned()));
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": text }));
        owner.announced = true;
        None
    }

    fn on_window_other(owner: &mut Owner<'_>, said: &Value) -> Option<PanelEnd> {
        let Some(action) = said.get("goal").and_then(Value::as_str) else {
            owner.emit(&json!({ "error": "A line sends a prompt, manages a goal, or ends the attempt" }));
            return None;
        };
        // `about` keeps an error of a goal apart from the answer to a line the card sent meanwhile.
        let refuse = |why: &str| { owner.emit(&json!({ "error": why, "about": "goal_set" })); None };
        if owner.driver.thread.is_empty() { return refuse("Codex's panel has not started this task's conversation yet"); }
        let expected = said.get("objective").and_then(Value::as_str).map(str::trim).filter(|o| !o.is_empty());
        let changed = |g: &relay::GoalState| expected.is_some_and(|o| o != g.objective.trim());
        let tid = &owner.driver.thread;
        let (params, what) = match action {
            "get" => (json!({ "threadId": tid }), "read"),
            "pause" | "resume" => {
                if action == "resume" && !owner.questions.is_empty() { return refuse("Codex's panel is waiting for your answer. Resolve it in the panel before resuming the goal"); }
                let (want, target, miss) = if action == "pause" { (true, "paused", "No active Codex goal to pause on this task") } else { (false, "active", "This Codex goal is not paused, blocked or stalled") };
                match &owner.driver.goal {
                    Some(g) if (if want { g.status == "active" } else { g.is_resumable() }) && !changed(g) => (json!({ "threadId": tid, "status": target }), action),
                    Some(g) if changed(g) => return refuse("The goal changed in Codex. Check the card before trying again"),
                    _ => return refuse(miss),
                }
            }
            "set" if !owner.questions.is_empty() => return refuse("Codex's panel is waiting for your answer. Resolve it in the panel first"),
            "set" => match expected {
                Some(obj) => (json!({ "threadId": tid, "status": "active", "objective": obj }), "set"),
                None => return refuse("Setting a goal requires non-empty objective text"),
            },
            _ => return refuse("A goal action is get, pause, resume or set"),
        };
        let (method, kind) = if what == "read" { ("thread/goal/get", "goal_get") } else { ("thread/goal/set", "goal_set") };
        let id = owner.ask(method, params, kind);
        if let Some(Err(why)) = owner.answers.remove(&id) { owner.emit(&json!({ "error": format!("Could not {what} the goal: {why}"), "about": kind })); }
        None
    }

    fn on_relay_hello(owner: &mut Owner<'_>, relay: &Value) {
        let open = relay["threads"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned);
        owner.driver.open.extend(open);
    }

    fn on_extension(owner: &mut Owner<'_>, ext: &Value) -> Option<PanelEnd> {
        let thread = ext["thread"].as_str()?;
        if matches!(ext["method"].as_str(), Some("thread/unsubscribe" | "thread/stop" | "thread/archive" | "thread/delete")) { owner.driver.open.retain(|t| t != thread); }
        else if owner.driver.thread.is_empty() { owner.driver.open.push(thread.to_owned()); }
        else if thread == owner.driver.thread { owner.seen = true; }
        None
    }
    fn on_refused(owner: &mut Owner<'_>, id: &str, why: String) -> Option<PanelEnd> { Self::answered(owner, id, Err(why)) }
    fn on_response(owner: &mut Owner<'_>, id: &str, ans: std::result::Result<Value, String>, _env: &Value) -> Option<PanelEnd> { Self::answered(owner, id, ans) }

    fn on_server_event(owner: &mut Owner<'_>, method: &str, params: &Value, ask_id: Option<&Value>, server: &Value) -> Option<PanelEnd> {
        let tid = params["threadId"].as_str().or_else(|| params["thread_id"].as_str())
            .or_else(|| params["conversationId"].as_str()).or_else(|| params["conversation_id"].as_str())
            .or_else(|| params["goal"]["threadId"].as_str()).or_else(|| params["goal"]["thread_id"].as_str());
        if owner.driver.thread.is_empty() || tid != Some(owner.driver.thread.as_str()) { return None; }
        match (method, ask_id) {
            ("thread/name/updated", None) => {
                if let Some(name) = params["threadName"].as_str()
                    .or_else(|| params["thread_name"].as_str())
                    .or_else(|| params["name"].as_str())
                {
                    Self::apply_title(owner, name);
                }
            }
            ("thread/goal/updated" | "thread/goal/cleared", None) => match relay::extract_goal_event(server) {
                Some(relay::GoalEvent::Updated(g)) => Self::apply_goal(owner, g),
                Some(relay::GoalEvent::Cleared { thread_id }) if thread_id == owner.driver.thread => Self::clear_goal(owner),
                _ => {}
            },
            ("turn/started", None) => {
                owner.driver.turn = params["turn"]["id"].as_str().map(str::to_owned);
                owner.busy = true; owner.driver.spoken = true; owner.reply.clear();
                Self::record_transcript_path(owner);
                if !std::mem::take(&mut owner.announced) { owner.working(); }
            }
            ("serverRequest/resolved", None) => {
                if request_id_key(&params["requestId"]).is_some_and(|k| owner.questions.remove(&k)) && owner.questions.is_empty() {
                    if owner.busy { owner.working(); }
                    else if let Some(g) = owner.driver.goal.clone().filter(|g| g.status == "active" || g.needs_attention() || g.status == "complete") {
                        Self::goal_rest_attention(owner, &g, false);
                    } else { owner.idle_ready(); }
                }
            }
            ("item/completed", None) => if params["item"]["type"] == "agentMessage" {
                if let Some(t) = params["item"]["text"].as_str() { owner.reply = t.to_owned(); }
            },
            ("turn/completed", None) => {
                let turn = &params["turn"];
                if let Some(last) = turn["items"].as_array().and_then(|items| {
                    items.iter().rev().find(|i| i["type"] == "agentMessage").and_then(|i| i["text"].as_str())
                }) { owner.reply = last.to_owned(); }
                owner.busy = false; owner.driver.turn = None;
                owner.driver.done = turn["id"].as_str().map(str::to_owned);
                owner.questions.clear(); owner.announced = false;
                let reply = std::mem::take(&mut owner.reply);
                match turn["status"].as_str().unwrap_or_default() {
                    "completed" => {
                        owner.event(json!({ "hook_event_name": "Stop", "last_assistant_message": reply }));
                        if owner.interrupting.is_none() {
                            if let Some(g) = owner.driver.goal.clone().filter(|g| g.status == "active" || g.needs_attention()) {
                                Self::goal_rest_attention(owner, &g, false);
                            }
                        }
                    }
                    "failed" => {
                        let error = turn["error"]["message"].as_str().unwrap_or("Codex did not say why").to_owned();
                        owner.event(json!({ "hook_event_name": "StopFailure", "error": error, "last_assistant_message": reply }));
                    }
                    _ => owner.event(json!({ "hook_event_name": "Interrupt" })),
                }
                Self::sync_index_title(owner);
                Self::record_transcript_path(owner);
                if owner.interrupting.is_some() { return Some(owner.stop_immediate("you asked with entomatica stop, and Codex interrupted the turn")); }
            }
            ("thread/closed", None) => {
                let why = "Codex closed the conversation";
                owner.step_line(&format!("Closed in Codex's panel: {why}"));
                return Some(PanelEnd::Closed(why.into(), "closed"));
            }
            (_, Some(id)) if (method.ends_with("/requestApproval") || matches!(
                method, "item/tool/requestUserInput" | "item/tool/requestOptionPicker" | "item/tool/requestSetupCodexContextPicker"
                    | "item/plan/requestImplementation" | "mcpServer/elicitation/request" | "execCommandApproval" | "applyPatchApproval"
            )) && request_id_key(id).is_some_and(|k| owner.questions.insert(k)) => {
                let fallback = if method.contains("Approval") { "Waiting for your approval in Codex's panel" } else { "Asked you something in Codex's panel" };
                let extracted = codex_wait_prompt(method, params);
                let line = extracted.as_deref().unwrap_or(fallback);
                let said = extracted.as_deref().unwrap_or("");
                let _ = owner.db.set_fact(owner.claim.id, "said", &json!({ "attempt": owner.claim.attempt, "text": said }).to_string());
                owner.waiting(method, line);
            }
            _ => {}
        }
        None
    }
}

struct Opening { task: Task, folder: String, model: String, prompt: Option<String> }

pub fn run(db: &mut Board, id: u32, window: Option<u32>) -> Result<u8> {
    let (_, key) = validate_ticket(db, id, "codex", |t| one_sign_in(&t.provider, &t.place, &t.account))?;
    let window = window.with_context(|| format!("Name the editor window with  entomatica panel {id} --window PID,  where PID is the process id of its extension host"))?;
    let (link, server_pid) = relay::connect_pid(window).map_err(|why| anyhow::anyhow!(
        "{NO_RELAY} ({why:#}). Connect Codex's panel to Entomatica, reload this window so that Codex starts again through entomatica-codex, then open task #{id} again. If no editor opens it within two minutes, it returns to Queued"
    ))?;
    let (claim, opening) = adopt_task(db, id, &key, "codex", |db, claim| {
        let (mut task, folder) = (db.task(id)?, forward(&checkout(&db.project, claim)?));
        task.attempt = claim.attempt;
        let (model, note) = models::started_checked(db, &task, db.fact(id, "allow_unlisted")?.as_deref() == Some("1"))?;
        if let Some(note) = note { eprintln!("{note}"); }
        Ok(Opening { prompt: relay_prompt(db, id, claim.attempt, &task.session)?, task, folder, model })
    })?;
    let out = stdout_out();
    emit_ready(&out, &claim, &opening.task, &opening.folder, &forward(&db.project), opening.prompt.as_deref().unwrap_or(""), &opening.model, &mode(&opening.task.permission), Some(window));
    let (send, heard) = spawn_panel_readers(link, io::stdin(), out.clone());
    emit(&out, &own(db, claim, &opening, send, out.clone(), heard, server_pid)?);
    Ok(0)
}

pub fn run_attach(db: &mut Board, id: u32, window: Option<u32>) -> Result<u8> {
    crate::home::require(db)?;
    let window = window.with_context(|| format!("Name the editor window with  entomatica panel {id} --attach --window PID,  where PID is the process id of its extension host"))?;
    let (link, server_pid) = relay::connect_pid(window).map_err(|why| anyhow::anyhow!(
        "{NO_RELAY} ({why:#}). Connect Codex's panel to Entomatica and restart extensions so Codex runs through entomatica-codex"
    ))?;
    let (claim, _same_attempt) = db.attach_panel(id, "codex")?;
    let _ = db.listens(&claim, "codex");
    let mut task = db.task(id)?;
    task.attempt = claim.attempt;
    let folder = forward(&existing_cwd(db, &task));
    let model = task.model.clone();
    let opening = Opening { prompt: None, task, folder, model };
    let out = stdout_out();
    emit_ready(&out, &claim, &opening.task, &opening.folder, &forward(&db.project), "", &opening.model, &mode(&opening.task.permission), Some(window));
    let (send, heard) = spawn_panel_readers(link, io::stdin(), out.clone());
    emit(&out, &own(db, claim, &opening, send, out.clone(), heard, server_pid)?);
    Ok(0)
}

fn own(db: &mut Board, claim: Claim, opening: &Opening, to: wire::Pipe, out: Out, heard: Receiver<Heard>, server_pid: u32) -> Result<Value> {
    let (fresh, mut sent) = (opening.task.session.is_empty(), false);
    let end = {
        let driver = CodexDriver {
            model: opening.model.clone(),
            effort: opening.task.effort.clone(),
            permission: opening.task.permission.clone(),
            ..CodexDriver::default()
        };
        let mut owner = RelayOwner::new(db, &claim, to, out, heard, driver).with_server_pid(server_pid);
        let end = begin(&mut owner, opening, &mut sent).unwrap_or_else(|e| e);
        sent |= owner.driver.spoken;
        end
    };
    finalize_end(db, claim, end, "Codex's panel", fresh && !sent)
}

fn begin(owner: &mut Owner<'_>, opening: &Opening, sent: &mut bool) -> std::result::Result<PanelEnd, PanelEnd> {
    let (task, id, attempt) = (&opening.task, owner.claim.id, owner.claim.attempt);
    owner.wait_ready()?;
    let mut started_name = None::<String>;
    if task.session.is_empty() {
        let mut params = Map::from_iter([("cwd".into(), json!(opening.folder))]);
        if !opening.model.is_empty() { params.insert("model".into(), json!(opening.model)); }
        if let Some((a, s, r)) = provider::codex_limits(&task.permission) {
            params.extend([("approvalPolicy".into(), json!(a)), ("sandbox".into(), json!(s)), ("approvalsReviewer".into(), json!(r))]);
        }
        let project = task.isolated.then(|| forward(&owner.db.project));
        params.insert("developerInstructions".into(), json!(hooks::brief(owner.db, id, project.as_deref())));
        let env_map: Map<String, Value> = provider::identity(owner.db, id, attempt).into_iter().map(|(k, v)| (k, json!(v))).collect();
        params.insert("config".into(), json!({ "shell_environment_policy.set": env_map }));
        let started = match owner.answer("thread/start", Value::Object(params)) {
            Ok(s) => s, Err(Ok(w)) => return Err(owner.fail(w, "refused")), Err(Err(e)) => return Err(e),
        };
        let Some(thread) = started["thread"]["id"].as_str().filter(|t| !t.is_empty()) else {
            return Err(owner.fail("Codex did not name the thread it started".into(), "refused"));
        };
        started_name = started["thread"]["name"].as_str().map(str::to_owned);
        owner.driver.thread = thread.to_owned();
    } else { owner.driver.thread = task.session.clone(); }
    let thread = owner.driver.thread.clone();
    owner.bind_conversation(&thread, "thread")?;
    CodexDriver::record_transcript_path(owner);
    if let Some(name) = started_name.as_deref() { CodexDriver::apply_title(owner, name); }
    else if !task.session.is_empty() { CodexDriver::sync_index_title(owner); }
    // Its tab may be open from before, and then Codex's extension names it no more.
    owner.seen |= owner.driver.open.contains(&thread);
    if task.named && task.session.is_empty() { owner.ask("thread/name/set", json!({ "threadId": thread, "name": task.title }), "name"); }
    let goal_get = (!task.session.is_empty()
        && owner.db.fact(id, GOAL_FACT).ok().flatten().is_some_and(|r| !matches!(r.trim(), "" | "null")))
        .then(|| owner.ask("thread/goal/get", json!({ "threadId": thread }), "goal_get"));
    owner.emit(&json!({ "open": { "uri": format!("openai-codex://route/local/{thread}"), "editor": EDITOR, "thread": thread } }));
    if let Some(goal_id) = goal_get {
        let _ = owner.until(std::time::Duration::from_secs(5), |o| !o.asked.contains_key(&goal_id))?;
    }
    if let Some(prompt) = &opening.prompt {
        if !owner.until(opened_timeout("ENTOMATICA_CODEX_OPEN_MS"), |o| o.seen)? { return Err(owner.fail(UNOPENED.into(), "unopened")); }
        let params = owner.driver.turn_start_params(&thread, prompt);
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt }));
        owner.announced = true;
        match owner.answer("turn/start", params) {
            Ok(res) => {
                *sent = true;
                CodexDriver::running(owner, &res);
                if task.goal_mode && task.session.is_empty() {
                    let trimmed = prompt.trim();
                    if !trimmed.is_empty() {
                        let objective = if trimmed.chars().count() <= 4000 { trimmed.to_owned() } else {
                            "Complete the entire task in the first user message, respecting all its constraints and completion criteria.".to_owned()
                        };
                        owner.ask("thread/goal/set", json!({ "threadId": thread, "status": "active", "objective": objective }), "goal_set");
                    }
                }
            }
            Err(Ok(w)) => { owner.event(json!({ "hook_event_name": "Interrupt" })); return Err(owner.fail(w, "refused")); }
            Err(Err(e)) => return Err(e),
        }
    }
    Ok(owner.run_reopen_loop(opening.prompt.is_none() && !task.session.is_empty(), EVERY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;
    use std::io::BufRead;
    use std::sync::mpsc::{self, Sender};
    use std::thread;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(20);
    struct Far { asked: Receiver<Value>, tell: Sender<Heard> }
    impl Far {
        fn next(&self, method: &str) -> Value {
            let asked = self.asked.recv_timeout(WAIT).unwrap_or_else(|_| panic!("the owner never asked for {method}"));
            assert_eq!(asked["method"], method, "{asked}");
            asked
        }
        fn relay(&self, m: Value) { let _ = self.tell.send(Heard::Relay(Some(m))); }
        fn server(&self, m: Value) { self.relay(json!({ "server": m })); }
        fn answer(&self, to: &Value, r: Value) { self.server(json!({ "id": to["id"], "result": r })); }
        fn begin(&self) {
            self.relay(json!({ "relay": { "ready": true } }));
            self.answer(&self.next("thread/start"), json!({ "thread": { "id": "thread-1" } }));
            self.relay(json!({ "extension": { "method": "thread/resume", "thread": "thread-1" } }));
        }
        fn turn(&self, method: &str, id: &str, status: &str) {
            self.server(json!({ "method": method, "params": { "threadId": "thread-1", "turn": { "id": id, "status": status, "items": [] } } }));
        }
    }

    fn attempt(prompt: &str, check: impl FnOnce(&mut Board, Claim, Opening, wire::Pipe, Far, Receiver<Heard>)) {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("repo");
        std::fs::create_dir_all(&project).unwrap();
        let before = std::env::var_os("ENTOMATICA_HOME");
        std::env::set_var("ENTOMATICA_HOME", root.join("home"));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Board::init(&project, 2).unwrap();
            let mut db = Board::open(&project).unwrap();
            let id = db.add(Some("Shed"), false, false, &Fields {
                provider: Some("codex".into()), place: Some("panel".into()), prompt: Some(prompt.into()), ..Fields::default()
            }).unwrap();
            let claim = db.claim(Some(id)).unwrap();
            db.listens(&claim, "codex").unwrap();
            let opening = Opening { task: db.task(id).unwrap(), folder: forward(&project), model: String::new(), prompt: db.prompt_once(id, claim.attempt).unwrap() };
            let (near, far) = crate::panel::mock_pair();
            let (note, asked) = mpsc::channel();
            thread::spawn(move || { for l in far.recv.lines().map_while(std::result::Result::ok) { if note.send(serde_json::from_str(&l).unwrap()).is_err() { break; } } });
            let (tell, heard) = mpsc::channel();
            check(&mut db, claim, opening, near.send, Far { asked, tell }, heard);
        }));
        match before { Some(h) => std::env::set_var("ENTOMATICA_HOME", h), None => std::env::remove_var("ENTOMATICA_HOME") }
        if let Err(p) = outcome { std::panic::resume_unwind(p); }
    }

    fn owned(prompt: &str, play: impl FnOnce(Far) + Send + 'static) -> (Value, String) {
        let mut kept = (Value::Null, String::new());
        attempt(prompt, |db, claim, opening, to, far, heard| {
            let (id, playing) = (claim.id, thread::spawn(move || play(far)));
            let ended = own(db, claim, &opening, to, stdout_out(), heard, std::process::id()).unwrap();
            playing.join().unwrap();
            kept = (ended["ended"].clone(), db.task(id).unwrap().session);
        });
        kept
    }

    #[test]
    fn a_conversation_the_person_typed_in_stays_the_tasks_own() {
        let (ended, session) = owned("", |far| {
            far.begin(); far.turn("turn/started", "turn-1", "inProgress"); far.turn("turn/completed", "turn-1", "completed");
            let _ = far.tell.send(Heard::Window(None));
        });
        assert_eq!((&ended["state"], session.as_str()), (&json!("review"), "thread-1"), "{ended}");
        let (ended, session) = owned("", |far| { far.begin(); let _ = far.tell.send(Heard::Window(None)); });
        assert_eq!((&ended["state"], session.as_str()), (&json!("review"), ""), "{ended}");
    }

    #[test]
    fn a_conversation_opened_again_waits_for_the_user_once_its_panel_has_it() {
        attempt("", |db, claim, mut opening, to, far, heard| {
            let (id, project) = (claim.id, db.project.clone());
            db.set_session(id, "thread-1").unwrap();
            opening.task = db.task(id).unwrap();
            let playing = thread::spawn(move || {
                let mut board = Board::open(&project).unwrap();
                let mut told = |test: &dyn Fn(&Task) -> bool| {
                    let until = Instant::now() + WAIT;
                    while !test(&board.task(id).unwrap()) && Instant::now() < until { thread::sleep(Duration::from_millis(20)); }
                    board.task(id).unwrap().attention
                };
                far.relay(json!({ "relay": { "ready": true } }));
                let before = told(&|t| t.state == "running");
                far.relay(json!({ "extension": { "method": "thread/resume", "thread": "thread-1" } }));
                let after = told(&|t| !t.attention.is_empty());
                let _ = far.tell.send(Heard::Window(None));
                (before, after)
            });
            own(db, claim, &opening, to, stdout_out(), heard, std::process::id()).unwrap();
            assert_eq!(playing.join().unwrap(), (String::new(), "idle".to_owned()));
        });
    }

    #[test]
    fn a_conversation_whose_tab_is_open_already_needs_no_new_word_from_it() {
        attempt("", |db, claim, mut opening, to, far, heard| {
            let (id, project) = (claim.id, db.project.clone());
            db.set_session(id, "thread-1").unwrap();
            opening.task = db.task(id).unwrap();
            let playing = thread::spawn(move || {
                far.relay(json!({ "relay": { "ready": true, "threads": ["thread-1"] } }));
                let (mut board, until) = (Board::open(&project).unwrap(), Instant::now() + WAIT);
                while board.task(id).unwrap().attention.is_empty() && Instant::now() < until { thread::sleep(Duration::from_millis(20)); }
                let attention = board.task(id).unwrap().attention;
                let _ = far.tell.send(Heard::Window(None));
                attention
            });
            own(db, claim, &opening, to, stdout_out(), heard, std::process::id()).unwrap();
            assert_eq!(playing.join().unwrap(), "idle");
        });
    }

    #[test]
    fn a_window_that_goes_as_the_prompt_is_sent_cuts_the_turn_off() {
        let (ended, _) = owned("Build it", |far| { far.begin(); far.next("turn/start"); let _ = far.tell.send(Heard::Window(None)); });
        assert_eq!((&ended["state"], &ended["how"]), (&json!("failed"), &json!("went")), "{ended}");
    }

    #[test]
    fn a_stop_that_meets_a_turn_on_its_way_interrupts_it() {
        attempt("", |db, claim, _, to, far, heard| {
            let mut owner = RelayOwner::new(db, &claim, to, stdout_out(), heard, CodexDriver { thread: "thread-1".into(), ..CodexDriver::default() });
            owner.seen = true;
            assert!(owner.window(r#"{"send":"Paint it"}"#).is_none());
            let sent = far.next("turn/start");
            if let Some(PanelEnd::Stopped(why, _)) = CodexDriver::on_stop(&mut owner) { panic!("the turn runs on after a stop that said: {why}"); }
            owner.relayed(json!({ "server": { "id": sent["id"], "result": { "turn": { "id": "turn-1" } } } }));
            assert!(CodexDriver::on_stop(&mut owner).is_none());
            assert_eq!(far.next("turn/interrupt")["params"], json!({ "threadId": "thread-1", "turnId": "turn-1" }));
            let end = owner.relayed(json!({ "server": { "method": "turn/completed", "params": {
                "threadId": "thread-1", "turn": { "id": "turn-1", "status": "interrupted", "items": [] } } } }));
            assert!(matches!(end, Some(PanelEnd::Stopped(_, "stopped"))));
        });
    }

    #[test]
    fn approval_and_question_prompts_extract_real_text_and_fall_back_when_empty() {
        assert_eq!(
            codex_wait_prompt("item/commandExecution/requestApproval", &json!({
                "threadId": "t1", "command": "cargo test --locked", "reason": "Run unit tests"
            })).as_deref(),
            Some("Approve command: cargo test --locked — Run unit tests")
        );
        assert_eq!(
            codex_wait_prompt("execCommandApproval", &json!({
                "conversationId": "t1", "command": ["git", "commit", "-m", "fix bug"], "reason": "Commit changes"
            })).as_deref(),
            Some("Approve command: git commit -m \"fix bug\" — Commit changes")
        );
        assert_eq!(
            codex_wait_prompt("applyPatchApproval", &json!({
                "conversationId": "t1", "fileChanges": { "src/a.rs": { "type": "update" }, "src/b.rs": { "type": "add" } },
                "reason": "Write outside workspace"
            })).as_deref(),
            Some("Approve edits (src/a.rs, src/b.rs): Write outside workspace")
        );
        assert_eq!(
            codex_wait_prompt("item/tool/requestUserInput", &json!({
                "threadId": "t1",
                "questions": [{
                    "id": "q1", "header": "Storage", "question": "Which backend should we target?",
                    "options": [{ "label": "SQLite", "description": "Local" }, { "label": "Postgres", "description": "Remote" }]
                }]
            })).as_deref(),
            Some("Which backend should we target? (Options: SQLite, Postgres)")
        );
        assert_eq!(
            codex_wait_prompt("mcpServer/elicitation/request", &json!({
                "threadId": "t1", "serverName": "github", "message": "Authorize repo access", "url": "https://example.test/auth"
            })).as_deref(),
            Some("github: Authorize repo access (https://example.test/auth)")
        );
        let long = "x".repeat(500);
        let clipped = codex_wait_prompt("item/commandExecution/requestApproval", &json!({ "command": long })).unwrap();
        assert!(clipped.chars().count() <= WAIT_PROMPT_MAX && clipped.ends_with('…'), "{clipped}");
        let fake_key = ["sk-", "1234567890abcdef1234"].concat();
        let redacted = codex_wait_prompt("item/commandExecution/requestApproval", &json!({
            "command": format!("curl -H 'Authorization: Bearer {fake_key}' https://example.test")
        })).unwrap();
        assert!(!redacted.contains(&fake_key), "{redacted}");
        assert_eq!(codex_wait_prompt("item/commandExecution/requestApproval", &json!({ "threadId": "t1", "itemId": "i1" })), None);
    }

    #[test]
    fn server_requests_record_real_prompt_and_thread_name_updates_untitled_tasks() {
        attempt("", |db, claim, _, to, _far, heard| {
            let id = claim.id;
            let tmp_codex = tempfile::tempdir().unwrap();
            let prev_codex = std::env::var_os("CODEX_HOME");
            std::env::set_var("CODEX_HOME", tmp_codex.path());
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut owner = RelayOwner::new(db, &claim, to, stdout_out(), heard, CodexDriver { thread: "thread-1".into(), ..CodexDriver::default() });
                assert!(owner.bind_conversation("thread-1", "thread").is_ok());
                // Real command approval sets both line and said; legacy conversationId is accepted too.
                owner.relayed(json!({ "server": { "id": "req-1", "method": "execCommandApproval", "params": {
                    "conversationId": "thread-1", "command": ["npm", "run", "build"], "reason": "Compile bundle"
                } } }));
                let task = owner.db.task(id).unwrap();
                assert_eq!(task.attention, "asked");
                assert_eq!(task.line, "Approve command: npm run build — Compile bundle");
                assert_eq!(task.said.as_deref(), Some("Approve command: npm run build — Compile bundle"));

                // Empty params falls back to generic line and clears stale said.
                owner.relayed(json!({ "server": { "method": "serverRequest/resolved", "params": { "threadId": "thread-1", "requestId": "req-1" } } }));
                owner.relayed(json!({ "server": { "id": "req-2", "method": "item/fileChange/requestApproval", "params": { "threadId": "thread-1" } } }));
                let task = owner.db.task(id).unwrap();
                assert_eq!(task.line, "Waiting for your approval in Codex's panel");
                assert_eq!(task.said, None);

                // Untitled task picks up provider-emitted thread/name/updated title.
                assert!(!owner.db.named(id).unwrap());
                owner.relayed(json!({ "server": { "method": "thread/name/updated", "params": {
                    "threadId": "thread-1", "threadName": "Refactor panel approval prompts"
                } } }));
                assert_eq!(owner.db.task(id).unwrap().title, "Refactor panel approval prompts");

                // On turn/completed, local session_index.jsonl title updates untitled tasks too.
                std::fs::write(tmp_codex.path().join("session_index.jsonl"), format!(
                    "{}\n", json!({ "id": "thread-1", "thread_name": "Codex index title", "updated_at": "2026-12-27T01:00:00Z" })
                )).unwrap();
                owner.relayed(json!({ "server": { "method": "turn/completed", "params": {
                    "threadId": "thread-1", "turn": { "id": "turn-1", "status": "completed", "items": [] }
                } } }));
                assert_eq!(owner.db.task(id).unwrap().title, "Codex index title");

                // Once explicitly named by the user, thread/name/updated does not overwrite it.
                owner.db.edit(id, Some("User chosen title"), &Fields::default()).unwrap();
                assert!(owner.db.named(id).unwrap());
                owner.relayed(json!({ "server": { "method": "thread/name/updated", "params": {
                    "threadId": "thread-1", "threadName": "Provider tries again"
                } } }));
                assert_eq!(owner.db.task(id).unwrap().title, "User chosen title");
            }));
            match prev_codex { Some(v) => std::env::set_var("CODEX_HOME", v), None => std::env::remove_var("CODEX_HOME") }
            if let Err(p) = outcome { std::panic::resume_unwind(p); }
        });
    }
}
