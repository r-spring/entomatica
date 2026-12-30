//! Gated bidirectional action and UI event handlers for Add-on Protocol v2.
//!
//! No action silently starts tasks, switches models, or escapes trusted workspace roots.
//! UI actions dispatch live to connected `entomatica.ui_host` clients via an optional [`UiSink`]
//! callback while also appending to `ui_events.jsonl` as a durable bounded log.

use super::manifest::{self, Manifest};
use super::registry;
use crate::board::Board;
use crate::home;
use crate::plans;
use crate::session;
use crate::util::{fsx, path, time};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const UI_EVENTS_MAX_BYTES: u64 = 1024 * 1024;
const MAX_ADVICE_BYTES: usize = 16 * 1024;
const MAX_PANEL_MSG_BYTES: usize = 200 * 1024;
const MAX_OUTSIDE_PATH_BYTES: usize = 4096;
const MAX_URL_BYTES: usize = 2048;
const ALLOWED_VERDICTS: [&str; 4] = ["pass", "partial", "rejected", "withdrawn"];
const ALLOWED_SLOT_KINDS: [&str; 5] = ["pill", "badge", "advisor", "button", "section"];

/// Live UI host dispatch callback invoked by action handlers. Returns the number of connected
/// `entomatica.ui_host` clients notified.
pub(crate) type UiSink<'a> = &'a dyn Fn(&Value) -> usize;

pub(crate) fn ui_events_file() -> Result<PathBuf> {
    Ok(registry::addons_dir()?.join("ui_events.jsonl"))
}

pub(crate) fn append_ui_event(event: &Value) -> Result<()> {
    let file = ui_events_file()?;
    ensure!(
        !path::is_symlink_or_reparse(&file),
        "Refusing to write symlinked ui_events.jsonl"
    );
    if let Ok(meta) = fs::symlink_metadata(&file) {
        if meta.len() >= UI_EVENTS_MAX_BYTES {
            let rotated = file.with_extension("jsonl.1");
            if !path::is_symlink_or_reparse(&rotated) {
                let _ = fs::rename(&file, &rotated);
            }
        }
    }
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');

    let mut f = fsx::open_private_options()
        .create(true)
        .append(true)
        .open(&file)
        .with_context(|| format!("opening {}", file.display()))?;
    f.write_all(&line)?;
    f.flush()?;
    Ok(())
}

fn dispatch_and_log(event: &Value, sink: Option<UiSink<'_>>) -> Result<usize> {
    let notified = sink.map_or(0, |f| f(event));
    append_ui_event(event)?;
    Ok(notified)
}

struct TaskFocusMeta {
    place: String,
    provider: String,
    session: String,
    root: PathBuf,
}

fn task_focus_meta(board: &Board, task_id: u32) -> Result<TaskFocusMeta> {
    let row: Option<(bool, String, String, String)> = board
        .conn()
        .query_row(
            "SELECT isolated, place, provider, session FROM tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    let (isolated, place, provider, session_id) =
        row.with_context(|| format!("Unknown task #{task_id}"))?;
    let wt = session::folder(&board.project, task_id);
    let root = if isolated && wt.is_dir() {
        wt
    } else {
        board.project.clone()
    };
    Ok(TaskFocusMeta {
        place,
        provider,
        session: session_id,
        root,
    })
}

fn safe_text_len(v: &Value, max_bytes: usize, label: &str) -> Result<()> {
    let n = serde_json::to_vec(v)?.len();
    ensure!(n <= max_bytes, "{label} exceeds {max_bytes} bytes");
    Ok(())
}

fn reject_script_strings(v: &Value) -> bool {
    match v {
        Value::String(s) => {
            let low = s.to_ascii_lowercase();
            !(low.contains("<script")
                || low.contains("javascript:")
                || low.contains("onerror=")
                || low.contains("onload="))
        }
        Value::Array(items) => items.iter().all(reject_script_strings),
        Value::Object(map) => map.values().all(reject_script_strings),
        _ => true,
    }
}

fn validate_outside_local_path(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= MAX_OUTSIDE_PATH_BYTES,
        "Path must be non-empty and at most {MAX_OUTSIDE_PATH_BYTES} bytes"
    );
    ensure!(
        !trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
        "Path must not contain control characters or NUL bytes"
    );
    let expanded = if trimmed == "~" {
        path::user_home().context("Could not resolve user home directory")?
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = path::user_home().context("Could not resolve user home directory")?;
        home.join(rest)
    } else {
        ensure!(
            !trimmed.starts_with('~'),
            "Only current-user ~/ paths or absolute local paths are allowed"
        );
        PathBuf::from(trimmed)
    };
    ensure!(
        !path::is_unc_path(&expanded),
        "Refusing UNC or network path"
    );
    ensure!(
        expanded.is_absolute(),
        "Outside-worktree path must be an absolute local path or ~/..."
    );
    for comp in expanded.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            ensure!(
                !path::is_windows_reserved_name(&s),
                "Path contains a reserved device name"
            );
        }
    }
    let normalized = path::normalize_lexical(&path::strip_verbatim(&expanded));
    ensure!(
        !path::is_unc_path(&normalized) && normalized.is_absolute(),
        "Resolved path must remain a local absolute path"
    );
    ensure!(
        !path::is_symlink_or_reparse(&normalized),
        "Refusing to focus symlink or reparse point"
    );
    Ok(normalized)
}

fn validate_http_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= MAX_URL_BYTES,
        "URL must be non-empty and at most {MAX_URL_BYTES} bytes"
    );
    ensure!(
        !trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f),
        "URL must not contain whitespace or control characters"
    );
    let (scheme, rest) = if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        ("http://", &trimmed[7..])
    } else if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        ("https://", &trimmed[8..])
    } else {
        anyhow::bail!("open.url only permits http:// or https:// URLs");
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    ensure!(!authority.is_empty(), "URL must include a host");
    ensure!(
        !authority.contains('@'),
        "URL must not contain embedded credentials"
    );
    let normalized = format!("{scheme}{rest}");
    ensure!(
        reject_script_strings(&Value::String(normalized.clone())),
        "URL contains disallowed content"
    );
    Ok(normalized)
}

pub(crate) fn focus_session(
    addon_id: &str,
    board: &Board,
    board_id: &str,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("focus.session requires task_id")?,
    )
    .context("Invalid task_id")?;
    let agent_id = params.get("agent_id").and_then(Value::as_str);
    let meta = task_focus_meta(board, task_id)?;
    let cwd = meta.root.to_string_lossy().into_owned();
    let session_opt = (!meta.session.is_empty()).then_some(meta.session.as_str());
    let provider_opt = (!meta.provider.is_empty()).then_some(meta.provider.as_str());

    let event = json!({
        "op": "focus.session",
        "type": "focus.session",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "agent_id": agent_id,
        "place": meta.place,
        "provider": provider_opt,
        "session": session_opt,
        "session_id": session_opt,
        "cwd": cwd,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "focused": true,
        "place": meta.place,
        "dispatched": notified > 0
    }))
}

pub(crate) fn focus_file(
    addon_id: &str,
    board: &Board,
    board_id: &str,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let outside_worktree = params
        .get("outside_worktree")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let task_id = match params.get("task_id").and_then(Value::as_u64) {
        Some(n) => Some(u32::try_from(n).context("Invalid task_id")?),
        None if outside_worktree => None,
        None => anyhow::bail!("focus.file requires task_id"),
    };
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .context("focus.file requires path")?;
    let mode = params
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("open");
    ensure!(
        matches!(mode, "open" | "diff"),
        "mode must be 'open' or 'diff'"
    );
    let line = params.get("line").and_then(Value::as_u64);
    let column = params.get("column").and_then(Value::as_u64);

    let (reported_path, resolved_target) = if outside_worktree {
        if let Some(tid) = task_id {
            let _ = task_focus_meta(board, tid)?;
        }
        let target = validate_outside_local_path(raw_path)?;
        (raw_path.trim().to_owned(), target)
    } else {
        let tid = task_id.expect("validated above");
        ensure!(
            manifest::valid_rel_path(raw_path),
            "Path must be a safe relative path inside the task workspace"
        );
        let meta = task_focus_meta(board, tid)?;
        let target = meta.root.join(raw_path);
        ensure!(
            !path::is_symlink_or_reparse(&target),
            "Refusing to focus symlink or reparse point"
        );
        ensure!(
            path::path_inside(&target, &meta.root),
            "Requested file path escapes the task workspace"
        );
        (raw_path.to_owned(), target)
    };

    let resolved_path = path::strip_verbatim(&resolved_target)
        .to_string_lossy()
        .into_owned();

    let event = json!({
        "op": "focus.file",
        "type": "focus.file",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "path": reported_path,
        "resolved_path": resolved_path,
        "mode": mode,
        "diff": mode == "diff",
        "line": line,
        "column": column,
        "outside_worktree": outside_worktree,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "opened": true,
        "dispatched": notified > 0
    }))
}

pub(crate) fn open_url(
    addon_id: &str,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let raw_url = params
        .get("url")
        .and_then(Value::as_str)
        .context("open.url requires url")?;
    let url = validate_http_url(raw_url)?;
    let board_id = params.get("board_id").and_then(Value::as_str);
    let task_id = params.get("task_id").and_then(Value::as_u64);

    let event = json!({
        "op": "open.url",
        "type": "open.url",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "url": url,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "requested": true,
        "dispatched": notified > 0
    }))
}

pub(crate) fn advice_publish(
    addon_id: &str,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let board_id = params
        .get("board_id")
        .and_then(Value::as_str)
        .context("advice.publish requires board_id")?;
    let target = params
        .get("target")
        .context("advice.publish requires target")?;
    let target_ok = match target {
        Value::String(s) => s == "composer",
        Value::Object(m) => m.get("task_id").and_then(Value::as_u64).is_some(),
        _ => false,
    };
    ensure!(
        target_ok,
        "advice.publish target must be \"composer\" or {{ \"task_id\": N }}"
    );

    let decision = params
        .get("decision")
        .filter(|v| v.is_object())
        .context("advice.publish requires decision object")?;
    safe_text_len(decision, MAX_ADVICE_BYTES, "decision")?;
    ensure!(
        reject_script_strings(decision),
        "decision contains disallowed script content"
    );

    let request_id = params.get("request_id").and_then(Value::as_str);
    let task_id = target.get("task_id").and_then(Value::as_u64);
    let event = json!({
        "op": "advice.publish",
        "type": "advice.publish",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "request_id": request_id,
        "target": target,
        "decision": decision,
        "advice": decision,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "published": true,
        "dispatched": notified > 0
    }))
}

pub(crate) fn plan_propose(
    addon_id: &str,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let board_id = params
        .get("board_id")
        .and_then(Value::as_str)
        .context("plan.propose requires board_id")?;
    let plan_v2 = params
        .get("plan_v2")
        .filter(|v| v.is_object())
        .context("plan.propose requires plan_v2 object")?;
    if let Err(errs) = plans::validate(plan_v2) {
        let joined = errs
            .into_iter()
            .take(5)
            .collect::<Vec<_>>()
            .join(" ");
        anyhow::bail!("Proposed plan failed validation: {joined}");
    }
    let request_id = params.get("request_id").and_then(Value::as_str);
    let draft_rev = params.get("draft_rev").and_then(Value::as_u64);
    let rationale = params.get("rationale_sidecar").unwrap_or(&Value::Null);
    ensure!(
        reject_script_strings(rationale),
        "rationale_sidecar contains disallowed script content"
    );

    let title = plan_v2.get("title").and_then(Value::as_str);
    let event = json!({
        "op": "plan.propose",
        "type": "plan.propose",
        "addon_id": addon_id,
        "board_id": board_id,
        "request_id": request_id,
        "draft_rev": draft_rev,
        "title": title,
        "plan_v2": plan_v2,
        "plan": plan_v2,
        "rationale_sidecar": rationale,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "accepted": true,
        "draft_only": true,
        "dispatched": notified > 0
    }))
}

pub(crate) fn verdict_record(addon_id: &str, board: &mut Board, params: &Value) -> Result<Value> {
    ensure!(
        params.get("user_confirmed").and_then(Value::as_bool) == Some(true),
        "verdict.record requires explicit user_confirmed: true"
    );
    ensure!(home::trusted(board)?, "Board trust revoked");
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("verdict.record requires task_id")?,
    )
    .context("Invalid task_id")?;
    let raw_verdict = params
        .get("verdict")
        .and_then(Value::as_str)
        .context("verdict.record requires verdict")?;
    // Normalize legacy VS Code "miss" alias cleanly to canonical "rejected" while preserving all
    // v2 verdicts ("pass", "partial", "rejected", "withdrawn").
    let verdict = match raw_verdict {
        "miss" => "rejected",
        other => other,
    };
    ensure!(
        ALLOWED_VERDICTS.contains(&verdict),
        "verdict must be one of: {}",
        ALLOWED_VERDICTS.join(", ")
    );
    let tag = params
        .get("tag")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if let Some(t) = tag {
        ensure!(
            t.chars().count() <= 64 && !t.chars().any(char::is_control),
            "Invalid verdict tag"
        );
    }

    let exists: bool = board.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
        [task_id],
        |r| r.get(0),
    )?;
    ensure!(exists, "Unknown task #{task_id}");

    // 1. Update board fact read by snapshot/UI (`task.grade`).
    board.set_fact(task_id, "horizon_grade", verdict)?;
    // 2. Emit canonical measurement events consumed by `src/measurement/collect.rs`.
    board.record(task_id, "measure.verdict", verdict)?;
    if let Some(t) = tag {
        board.record(task_id, "measure.tag", t)?;
    }
    // 3. Emit audit event attributing the explicit user-confirmed verdict to this add-on.
    let event_data = json!({
        "source": format!("addon:{addon_id}"),
        "verdict": verdict,
        "tag": tag
    });
    board.record(task_id, "addon.verdict", &event_data.to_string())?;
    let revision = board.last_event()?;

    Ok(json!({
        "saved": true,
        "verdict": verdict,
        "revision": revision
    }))
}

pub(crate) fn ui_slot_update(
    addon_id: &str,
    manifest: &Manifest,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let slot_id = params
        .get("slot_id")
        .and_then(Value::as_str)
        .context("ui.slot.update requires slot_id")?;
    let slot_decl = manifest
        .ui
        .slots
        .iter()
        .find(|s| s.id == slot_id)
        .with_context(|| format!("Slot '{slot_id}' is not declared in manifest.ui.slots"))?;

    let desc = params
        .get("descriptor")
        .context("ui.slot.update requires descriptor (object or null)")?;
    let cleared = desc.is_null();
    if !cleared {
        ensure!(
            desc.is_object(),
            "ui.slot.update descriptor must be an object or null"
        );
        let kind = desc
            .get("kind")
            .and_then(Value::as_str)
            .context("descriptor requires kind")?;
        ensure!(
            ALLOWED_SLOT_KINDS.contains(&kind),
            "descriptor kind must be one of: {}",
            ALLOWED_SLOT_KINDS.join(", ")
        );
        safe_text_len(desc, MAX_ADVICE_BYTES, "descriptor")?;
        ensure!(
            reject_script_strings(desc),
            "descriptor contains disallowed script content"
        );
    }

    let board_id = params.get("board_id").and_then(Value::as_str);
    let task_id = params.get("task_id").and_then(Value::as_u64);
    let event = json!({
        "op": "ui.slot.update",
        "type": "ui.slot.update",
        "addon_id": addon_id,
        "slot_id": slot_id,
        "mount": slot_decl.mount,
        "board_id": board_id,
        "task_id": task_id,
        "descriptor": desc,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "updated": true,
        "cleared": cleared,
        "dispatched": notified > 0
    }))
}

pub(crate) fn ui_panel_post(
    addon_id: &str,
    manifest: &Manifest,
    params: &Value,
    sink: Option<UiSink<'_>>,
) -> Result<Value> {
    let panel_id = params
        .get("panel_id")
        .and_then(Value::as_str)
        .context("ui.panel.post requires panel_id")?;
    ensure!(
        manifest.ui.panels.iter().any(|p| p.id == panel_id),
        "Panel '{panel_id}' is not declared in manifest.ui.panels"
    );
    let message = params
        .get("message")
        .filter(|v| v.is_object())
        .context("ui.panel.post requires message object")?;
    safe_text_len(message, MAX_PANEL_MSG_BYTES, "message")?;

    let event = json!({
        "op": "ui.panel.post",
        "type": "ui.panel.post",
        "addon_id": addon_id,
        "panel_id": panel_id,
        "message": message,
        "at": time::now_u64()
    });
    let notified = dispatch_and_log(&event, sink)?;

    Ok(json!({
        "posted": true,
        "dispatched": notified > 0
    }))
}

// Unused helper guard if path::Path is only referenced conditionally
#[allow(dead_code)]
fn _path_ref(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn sample_manifest() -> Manifest {
        let raw = json!({
            "schema": 2,
            "id": "example.spatial-monitor",
            "name": "Spatial Monitor",
            "version": "2.0.0",
            "description": "3D live monitor",
            "publisher": { "name": "Test", "ed25519": null },
            "mode": "hybrid",
            "requires": ["ui.slots", "ui.panel"],
            "optional": [],
            "ui": {
                "panels": [{ "id": "monitor", "title": "Spatial Monitor", "entry": "ui/page.html", "placement": "floating" }],
                "slots": [
                    { "id": "status-pill", "mount": "bar.pill" },
                    { "id": "clash-badge", "mount": "card.badge" }
                ]
            },
            "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
        });
        manifest::parse_manifest(&serde_json::to_vec(&raw).unwrap()).unwrap()
    }

    #[test]
    fn actions_dispatch_live_to_sink_and_validate_paths_urls_slots_and_verdicts() -> Result<()> {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        let tmp_home = tempfile::tempdir()?;
        let tmp_proj = tempfile::tempdir()?;
        let tmp_outside = tempfile::tempdir()?;
        let home_dir = tmp_home.path().canonicalize()?;
        let proj_dir = tmp_proj.path().canonicalize()?;
        let outside_file = tmp_outside.path().canonicalize()?.join("outside.txt");
        fs::write(&outside_file, "hello")?;
        fs::create_dir_all(proj_dir.join("src"))?;
        fs::write(proj_dir.join("src/lib.rs"), "pub fn x() {}")?;
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");

        let res = (|| -> Result<()> {
            Board::init(&proj_dir, 2)?;
            let mut board = Board::open(&proj_dir)?;
            home::trust(&board)?;
            let board_id = board.pref("board")?.unwrap();
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, session, attempt, isolated, place, attention, line, created, updated, needs, reports) \
                 VALUES ('Test task', 'Do work', 'running', 'claude', 'opus', 'sess-123', 1, 0, 'panel', 'working', '', unixepoch(), unixepoch(), '', 0)",
                [],
            )?;
            let task_id = 1u32;

            let dispatched = RefCell::new(Vec::<Value>::new());
            let sink = |ev: &Value| -> usize {
                dispatched.borrow_mut().push(ev.clone());
                1
            };

            // 1. focus.session includes provider + session + cwd
            let r_sess = focus_session(
                "example.spatial-monitor",
                &board,
                &board_id,
                &json!({ "task_id": task_id }),
                Some(&sink),
            )?;
            assert_eq!(r_sess["focused"], true);
            assert_eq!(r_sess["dispatched"], true);
            let ev0 = dispatched.borrow()[0].clone();
            assert_eq!(ev0["op"], "focus.session");
            assert_eq!(ev0["provider"], "claude");
            assert_eq!(ev0["session"], "sess-123");

            // 2. focus.file inside worktree with diff + line/column
            let r_file = focus_file(
                "example.spatial-monitor",
                &board,
                &board_id,
                &json!({ "task_id": task_id, "path": "src/lib.rs", "mode": "diff", "line": 42, "column": 3 }),
                Some(&sink),
            )?;
            assert_eq!(r_file["opened"], true);
            let ev1 = dispatched.borrow()[1].clone();
            assert_eq!(ev1["op"], "focus.file");
            assert_eq!(ev1["diff"], true);
            assert_eq!(ev1["line"], 42);
            assert_eq!(ev1["outside_worktree"], false);

            // 3. focus.file outside_worktree without task_id succeeds for valid local file, rejects UNC
            let r_out = focus_file(
                "example.spatial-monitor",
                &board,
                &board_id,
                &json!({ "path": outside_file.to_string_lossy(), "outside_worktree": true }),
                Some(&sink),
            )?;
            assert_eq!(r_out["opened"], true);
            let ev2 = dispatched.borrow()[2].clone();
            assert_eq!(ev2["outside_worktree"], true);
            assert!(ev2["resolved_path"].as_str().unwrap().ends_with("outside.txt"));

            assert!(focus_file(
                "example.spatial-monitor",
                &board,
                &board_id,
                &json!({ "path": r"\\server\share\file.txt", "outside_worktree": true }),
                Some(&sink),
            )
            .is_err());

            // 4. open.url accepts https, rejects javascript: and credentials
            let r_url = open_url(
                "example.spatial-monitor",
                &json!({ "url": "https://example.com/docs" }),
                Some(&sink),
            )?;
            assert_eq!(r_url["requested"], true);
            assert_eq!(r_url["dispatched"], true);
            assert!(open_url("example.spatial-monitor", &json!({ "url": "javascript:alert(1)" }), Some(&sink)).is_err());
            assert!(open_url("example.spatial-monitor", &json!({ "url": "https://u:p@example.com/" }), Some(&sink)).is_err());
            assert!(open_url("example.spatial-monitor", &json!({ "url": "file:///etc/passwd" }), Some(&sink)).is_err());

            // 5. ui.slot.update includes mount, optional task_id, and supports null descriptor clear
            let m = sample_manifest();
            let r_slot = ui_slot_update(
                "example.spatial-monitor",
                &m,
                &json!({
                    "slot_id": "clash-badge",
                    "board_id": board_id,
                    "task_id": task_id,
                    "descriptor": { "kind": "badge", "text": "Clash", "tone": "warn" }
                }),
                Some(&sink),
            )?;
            assert_eq!(r_slot["updated"], true);
            assert_eq!(r_slot["cleared"], false);
            assert_eq!(dispatched.borrow().last().unwrap()["mount"], "card.badge");
            assert_eq!(dispatched.borrow().last().unwrap()["task_id"], task_id);

            let r_clear = ui_slot_update(
                "example.spatial-monitor",
                &m,
                &json!({ "slot_id": "clash-badge", "task_id": task_id, "descriptor": null }),
                Some(&sink),
            )?;
            assert_eq!(r_clear["cleared"], true);
            assert!(dispatched.borrow().last().unwrap()["descriptor"].is_null());

            // 6. ui.panel.post accepts > 32 KiB payloads (up to 200 KiB)
            let big = "a".repeat(64 * 1024);
            let r_panel = ui_panel_post(
                "example.spatial-monitor",
                &m,
                &json!({ "panel_id": "monitor", "message": { "v": 1, "blob": big } }),
                Some(&sink),
            )?;
            assert_eq!(r_panel["posted"], true);

            // 7. verdict.record writes horizon_grade + measure.verdict + measure.tag + addon.verdict
            let r_verd = verdict_record(
                "example.spatial-monitor",
                &mut board,
                &json!({ "task_id": task_id, "verdict": "partial", "tag": "correction", "user_confirmed": true }),
            )?;
            assert_eq!(r_verd["saved"], true);
            assert_eq!(r_verd["verdict"], "partial");
            assert_eq!(board.fact(task_id, "horizon_grade")?.as_deref(), Some("partial"));
            let ev_kinds: Vec<String> = {
                let mut stmt = board
                    .conn()
                    .prepare("SELECT kind FROM events WHERE task=?1 ORDER BY id")?;
                let list: Vec<String> = stmt
                    .query_map([task_id], |r| r.get(0))?
                    .filter_map(std::result::Result::ok)
                    .collect();
                list
            };
            assert!(ev_kinds.iter().any(|k| k == "measure.verdict"));
            assert!(ev_kinds.iter().any(|k| k == "measure.tag"));
            assert!(ev_kinds.iter().any(|k| k == "addon.verdict"));

            // 8. verdict_record rejects unconfirmed calls and normalizes legacy "miss" -> "rejected"
            assert!(verdict_record(
                "example.spatial-monitor",
                &mut board,
                &json!({ "task_id": task_id, "verdict": "pass", "user_confirmed": false }),
            )
            .is_err());
            let r_miss = verdict_record(
                "example.spatial-monitor",
                &mut board,
                &json!({ "task_id": task_id, "verdict": "miss", "user_confirmed": true }),
            )?;
            assert_eq!(r_miss["verdict"], "rejected");

            // 9. advice_publish dispatches to sink and blocks script injection
            let r_adv = advice_publish(
                "example.spatial-monitor",
                &json!({
                    "board_id": board_id,
                    "target": "composer",
                    "decision": { "status": "recommend", "headline": "Use sonnet" }
                }),
                Some(&sink),
            )?;
            assert_eq!(r_adv["published"], true);
            assert_eq!(r_adv["dispatched"], true);
            assert_eq!(dispatched.borrow().last().unwrap()["op"], "advice.publish");
            assert!(advice_publish(
                "example.spatial-monitor",
                &json!({
                    "board_id": board_id,
                    "target": "composer",
                    "decision": { "headline": "<script>alert(1)</script>" }
                }),
                Some(&sink),
            )
            .is_err());

            Ok(())
        })();

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        res
    }
}
