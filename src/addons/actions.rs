//! Gated bidirectional action and UI event handlers for Add-on Protocol v2.
//!
//! No action silently starts tasks, switches models, or escapes trusted workspace roots.

use super::manifest::{self, Manifest};
use super::registry;
use crate::board::Board;
use crate::home;
use crate::plans;
use crate::session;
use crate::util::{path, time};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

const UI_EVENTS_MAX_BYTES: u64 = 1024 * 1024;
const MAX_ADVICE_BYTES: usize = 16 * 1024;
const MAX_PANEL_MSG_BYTES: usize = 32 * 1024;
const ALLOWED_VERDICTS: [&str; 4] = ["pass", "partial", "rejected", "withdrawn"];
const ALLOWED_SLOT_KINDS: [&str; 5] = ["pill", "badge", "advisor", "button", "section"];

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

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&file).with_context(|| format!("opening {}", file.display()))?;
    f.write_all(&line)?;
    f.flush()?;
    Ok(())
}

fn task_exists_and_root(board: &Board, task_id: u32) -> Result<(String, PathBuf)> {
    let row: Option<(bool, String)> = board
        .conn()
        .query_row(
            "SELECT isolated, place FROM tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let (isolated, place) = row.with_context(|| format!("Unknown task #{task_id}"))?;
    let wt = session::folder(&board.project, task_id);
    let root = if isolated && wt.is_dir() {
        wt
    } else {
        board.project.clone()
    };
    Ok((place, root))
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
            !(low.contains("<script") || low.contains("javascript:") || low.contains("onerror=") || low.contains("onload="))
        }
        Value::Array(items) => items.iter().all(reject_script_strings),
        Value::Object(map) => map.values().all(reject_script_strings),
        _ => true,
    }
}

pub(crate) fn focus_session(addon_id: &str, board: &Board, board_id: &str, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("focus.session requires task_id")?,
    )
    .context("Invalid task_id")?;
    let agent_id = params.get("agent_id").and_then(Value::as_str);
    let (place, _) = task_exists_and_root(board, task_id)?;

    append_ui_event(&json!({
        "type": "focus.session",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "agent_id": agent_id,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "focused": true, "place": place }))
}

pub(crate) fn focus_file(addon_id: &str, board: &Board, board_id: &str, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("focus.file requires task_id")?,
    )
    .context("Invalid task_id")?;
    let rel = params
        .get("path")
        .and_then(Value::as_str)
        .context("focus.file requires path")?;
    ensure!(
        manifest::valid_rel_path(rel),
        "Path must be a safe relative path inside the task workspace"
    );
    let mode = params
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("open");
    ensure!(matches!(mode, "open" | "diff"), "mode must be 'open' or 'diff'");

    let (_, root) = task_exists_and_root(board, task_id)?;
    let target = root.join(rel);
    ensure!(
        !path::is_symlink_or_reparse(&target),
        "Refusing to focus symlink or reparse point"
    );
    ensure!(
        path::path_inside(&target, &root),
        "Requested file path escapes the task workspace"
    );

    append_ui_event(&json!({
        "type": "focus.file",
        "addon_id": addon_id,
        "board_id": board_id,
        "task_id": task_id,
        "path": rel,
        "mode": mode,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "opened": true }))
}

pub(crate) fn advice_publish(addon_id: &str, params: &Value) -> Result<Value> {
    let board_id = params
        .get("board_id")
        .and_then(Value::as_str)
        .context("advice.publish requires board_id")?;
    let target = params.get("target").context("advice.publish requires target")?;
    let target_ok = match target {
        Value::String(s) => s == "composer",
        Value::Object(m) => m.get("task_id").and_then(Value::as_u64).is_some(),
        _ => false,
    };
    ensure!(target_ok, "advice.publish target must be \"composer\" or {{ \"task_id\": N }}");

    let decision = params
        .get("decision")
        .filter(|v| v.is_object())
        .context("advice.publish requires decision object")?;
    safe_text_len(decision, MAX_ADVICE_BYTES, "decision")?;
    ensure!(reject_script_strings(decision), "decision contains disallowed script content");

    let request_id = params.get("request_id").and_then(Value::as_str);
    append_ui_event(&json!({
        "type": "advice.publish",
        "addon_id": addon_id,
        "board_id": board_id,
        "request_id": request_id,
        "target": target,
        "decision": decision,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "published": true }))
}

pub(crate) fn plan_propose(addon_id: &str, params: &Value) -> Result<Value> {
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
    ensure!(reject_script_strings(rationale), "rationale_sidecar contains disallowed script content");

    append_ui_event(&json!({
        "type": "plan.propose",
        "addon_id": addon_id,
        "board_id": board_id,
        "request_id": request_id,
        "draft_rev": draft_rev,
        "plan_v2": plan_v2,
        "rationale_sidecar": rationale,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "accepted": true, "draft_only": true }))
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
    let verdict = params
        .get("verdict")
        .and_then(Value::as_str)
        .context("verdict.record requires verdict")?;
    ensure!(
        ALLOWED_VERDICTS.contains(&verdict),
        "verdict must be one of: {}",
        ALLOWED_VERDICTS.join(", ")
    );
    let tag = params.get("tag").and_then(Value::as_str).map(str::trim);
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

    board.set_fact(task_id, "horizon_grade", verdict)?;
    let event_data = json!({
        "source": format!("addon:{addon_id}"),
        "verdict": verdict,
        "tag": tag
    });
    board.record(task_id, "addon.verdict", &event_data.to_string())?;
    let revision = board.last_event()?;

    Ok(json!({ "saved": true, "revision": revision }))
}

pub(crate) fn ui_slot_update(addon_id: &str, manifest: &Manifest, params: &Value) -> Result<Value> {
    let slot_id = params
        .get("slot_id")
        .and_then(Value::as_str)
        .context("ui.slot.update requires slot_id")?;
    ensure!(
        manifest.ui.slots.iter().any(|s| s.id == slot_id),
        "Slot '{slot_id}' is not declared in manifest.ui.slots"
    );
    let desc = params
        .get("descriptor")
        .filter(|v| v.is_object())
        .context("ui.slot.update requires descriptor object")?;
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
    ensure!(reject_script_strings(desc), "descriptor contains disallowed script content");

    append_ui_event(&json!({
        "type": "ui.slot.update",
        "addon_id": addon_id,
        "slot_id": slot_id,
        "descriptor": desc,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "updated": true }))
}

pub(crate) fn ui_panel_post(addon_id: &str, manifest: &Manifest, params: &Value) -> Result<Value> {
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

    append_ui_event(&json!({
        "type": "ui.panel.post",
        "addon_id": addon_id,
        "panel_id": panel_id,
        "message": message,
        "at": time::now_u64()
    }))?;

    Ok(json!({ "posted": true }))
}
