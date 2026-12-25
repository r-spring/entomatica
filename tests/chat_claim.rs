//! The chat board (F218), takeovers and answers only the user gives (F95, F188) and scoped sub-agent hooks
//! (F96), run against the library crate on throwaway SQLite files. No board, provider, network or
//! editor.

use entomatica::{chat, claim, subagent_hooks};

use serde_json::json;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn chat_cards() -> Vec<chat::ChatCard> {
    let c = |id, parent, closed| chat::ChatCard { id, title: format!("t{id}"), parent, closed };
    vec![c(1, None, false), c(2, None, false), c(3, Some(1), false), c(4, None, true)]
}

#[test]
fn chat_priority_is_parent_only_and_append_only() {
    let dir = scratch();
    let conn = chat::open(dir.path()).unwrap();
    let cards = chat_cards();

    let m = chat::post(&conn, &cards, Some(3), &[], false, "board-wide from a subtask").unwrap();
    assert_eq!(m.channel, "all");
    assert!(chat::notices(&m, &cards).is_empty());

    // A subtask never injects priority, whoever it names.
    let err = chat::post(&conn, &cards, Some(3), &[2], true, "x").unwrap_err().to_string();
    assert!(err.contains("subtask"), "{err}");
    // Priority needs explicit parent targets: not all, not a subtask, not self, not closed.
    assert!(chat::post(&conn, &cards, Some(1), &[], true, "x").is_err());
    assert!(chat::post(&conn, &cards, Some(1), &[3], true, "x").is_err());
    assert!(chat::post(&conn, &cards, Some(1), &[1], true, "x").is_err());
    assert!(chat::post(&conn, &cards, Some(1), &[4], true, "x").is_err());
    assert!(chat::post(&conn, &cards, None, &[99], false, "x").is_err());

    let p = chat::post(&conn, &cards, Some(1), &[2, 2], true, "stop and rebase").unwrap();
    assert_eq!(p.channel, "cards:2");
    let n = chat::notices(&p, &cards);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].0, 2);
    assert!(n[0].1.contains("Card 1 (t1)") && n[0].1.contains("stop and rebase"));
    let theirs = chat::post(&conn, &cards, None, &[1], true, "from the user").unwrap();
    assert!(chat::notices(&theirs, &cards)[0].1.contains("chat from the user"));

    let all = chat::read(&conn, &chat::ReadOptions::default()).unwrap();
    assert_eq!(all.len(), 3);
    let pri = chat::read(&conn, &chat::ReadOptions { priority_only: true, ..Default::default() }).unwrap();
    assert_eq!(pri.len(), 2);
    let since = chat::read(&conn, &chat::ReadOptions { since: Some(m.id), ..Default::default() }).unwrap();
    assert_eq!(since.first().map(|x| x.id), Some(p.id));
    let mine = chat::read(&conn, &chat::ReadOptions { card: Some(2), ..Default::default() }).unwrap();
    assert_eq!(mine.len(), 2);

    assert!(conn.execute("UPDATE chat SET body = 'x'", []).is_err());
    assert!(conn.execute("DELETE FROM chat", []).is_err());

    let args: Vec<String> = ["read", "--since", "1", "--priority", "--json"].iter().map(|s| s.to_string()).collect();
    let (out, _) = chat::cli(&conn, &cards, Some(2), &args).unwrap();
    let ui: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(ui[0]["from"], "1");
    assert_eq!(ui[0]["to"], json!(["2"]));
    assert_eq!(ui[1]["from"], "user");
}

fn card(id: u32, parent: Option<u32>, active: bool, done: bool) -> claim::Card {
    claim::Card { id, title: format!("c{id}"), parent, done, active }
}

#[test]
fn claim_takes_only_abandoned_cards_and_answers_need_robert() {
    let dir = scratch();
    let conn = claim::open(dir.path()).unwrap();
    // 1 runs 2 (idle) and 3 (live); 10 is another root that is live; 11 is idle under 10.
    let mut cards = vec![
        card(1, None, false, false),
        card(2, Some(1), false, false),
        card(3, Some(1), true, false),
        card(10, None, true, false),
        card(11, Some(10), false, false),
        card(12, Some(10), false, false),
    ];

    assert!(claim::claim(&conn, &cards, 10, 2, "").is_err(), "reason required");
    let err = claim::claim(&conn, &cards, 10, 3, "r").unwrap_err().to_string();
    assert!(err.contains("not abandoned"), "{err}");
    let err = claim::claim(&conn, &cards, 10, 1, "r").unwrap_err().to_string();
    assert!(err.contains("root"), "{err}");
    let err = claim::claim(&conn, &cards, 1, 11, "r").unwrap_err().to_string();
    assert!(err.contains("still running"), "{err}");
    let out = claim::claim(&conn, &cards, 10, 2, "its run ended").unwrap();
    assert_eq!(out.moved, vec![2]);
    assert!(out.notices[0].text.starts_with("taken over by Card 10"));
    assert_eq!(claim::owner_of(&conn, &cards, 2).unwrap(), Some(10));
    assert!(claim::claim(&conn, &cards, 10, 2, "r").unwrap_err().to_string().contains("already yours"));

    // claim-tree refuses a run with anything live, all of it.
    assert!(claim::claim_tree(&conn, &cards, 1, 10, "r").is_err());
    cards[3].active = false;
    let out = claim::claim_tree(&conn, &cards, 1, 10, "run finished").unwrap();
    assert_eq!(out.moved, vec![2, 11, 12]);
    assert!(claim::claim_tree(&conn, &cards, 11, 1, "r").is_err(), "own run");

    // transfer only by the holder.
    assert!(claim::transfer(&conn, &cards, 10, 11, 2, "").is_err());
    let out = claim::transfer(&conn, &cards, 1, 11, 2, "you know it").unwrap();
    assert!(out.notices[0].text.starts_with("handed to Card 2"));

    // A live card is asked for, never taken; the answer needs the user's word.
    claim::request_takeover(&conn, &cards, 2, 3, "need its branch").unwrap();
    for word in [None, Some(claim::UserWord::Token("wrong".into())), Some(claim::UserWord::Token(String::new()))] {
        let err = claim::approve(&conn, &cards, Some(10), 3, word.as_ref(), Some("tok")).unwrap_err().to_string();
        assert!(err.contains("the user"), "{err}");
    }
    assert!(claim::approve(&conn, &cards, None, 3, Some(&claim::UserWord::Token("tok".into())), None).is_err(), "no token configured");
    assert!(claim::waiting(&conn, 3).unwrap().is_some(), "refusals leave the request waiting");
    // The asker's own run never answers its own request (2 and 11 are both in 1's run now).
    let err = claim::approve(&conn, &cards, Some(11), 3, Some(&claim::UserWord::Token("tok".into())), Some("tok")).unwrap_err().to_string();
    assert!(err.contains("own run"), "{err}");
    // A card session can never use --user (UserWord::Flag), even if a token is configured.
    let err = claim::approve(&conn, &cards, Some(10), 3, Some(&claim::UserWord::Flag), Some("tok")).unwrap_err().to_string();
    assert!(err.contains("the user"), "{err}");
    let out = claim::approve(&conn, &cards, Some(10), 3, Some(&claim::UserWord::Token("tok".into())), Some("tok")).unwrap();
    assert_eq!(out.event, Some("TakeoverGranted"));
    assert_eq!(claim::owner_of(&conn, &cards, 3).unwrap(), Some(2));
    assert!(out.notices.iter().any(|n| n.card == 2 && n.text == "Takeover granted by Card 10 (c10)"));
    assert!(claim::deny(&conn, &cards, None, 3, Some(&claim::UserWord::Flag), None).unwrap_err().to_string().contains("nothing waits"));

    // A plan preview: approve only, by token, never by its own run.
    claim::request_plan(&conn, 12).unwrap();
    let err = claim::deny(&conn, &cards, None, 12, Some(&claim::UserWord::Flag), None).unwrap_err().to_string();
    assert_eq!(err, "deny: plan previews can only be approved");
    let out = claim::approve(&conn, &cards, None, 12, Some(&claim::UserWord::Token("tok".into())), Some("tok")).unwrap();
    assert_eq!(out.event, Some("PlanApproved"));
    assert_eq!(out.notices[0].text, "Plan approved by the user");

    assert!(conn.execute("DELETE FROM claim_log", []).is_err());
    claim::request_plan(&conn, 12).unwrap();
    let args: Vec<String> = ["approve", "12"].iter().map(|s| s.to_string()).collect();
    let err = claim::cli(&conn, &cards, Some(10), Some("tok"), &args).unwrap_err().to_string();
    assert!(err.contains("the user"), "{err}");
    assert!(claim::waiting(&conn, 12).unwrap().is_some());
}

#[test]
fn claim_regressions_flag_tree_and_plan_conflict() {
    let dir = scratch();
    let conn = claim::open(dir.path()).unwrap();
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert!(mode.eq_ignore_ascii_case("wal"), "expected wal, got {mode}");

    let cards = vec![
        card(1, None, false, false),
        card(2, Some(1), false, false),
        card(10, None, false, false),
    ];

    // Stale takeover request on a moved child is cleared by claim_tree.
    claim::request_takeover(&conn, &cards, 2, 10, "want 10").unwrap();
    assert!(claim::waiting(&conn, 10).unwrap().is_some());
    claim::request_takeover(&conn, &cards, 10, 2, "want 2").unwrap();
    assert!(claim::waiting(&conn, 2).unwrap().is_some());
    // request_plan conflicts with an existing takeover ask on the same card.
    assert!(claim::request_plan(&conn, 2).is_err());

    // claim::cli rejects --user from a card session and rejects combining --user and --token.
    let user_args: Vec<String> = ["deny", "2", "--user"].iter().map(|s| s.to_string()).collect();
    assert!(claim::cli(&conn, &cards, Some(10), Some("tok"), &user_args).is_err());
    let both_args: Vec<String> = ["approve", "2", "--user", "--token", "tok"].iter().map(|s| s.to_string()).collect();
    assert!(claim::cli(&conn, &cards, None, Some("tok"), &both_args).is_err());

    // claim_tree moves card 2 and clears its stale takeover row.
    let out = claim::claim_tree(&conn, &cards, 10, 1, "idle run").unwrap();
    assert_eq!(out.moved, vec![2]);
    assert!(claim::waiting(&conn, 2).unwrap().is_none(), "stale takeover ask must be cleared");
    assert!(claim::waiting(&conn, 10).unwrap().is_some(), "unrelated ask stays");
}

#[test]
fn chat_regressions_limit_to_validation_and_text_file() {
    let dir = scratch();
    let conn = chat::open(dir.path()).unwrap();
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert!(mode.eq_ignore_ascii_case("wal"), "expected wal, got {mode}");
    let cards = chat_cards();

    // read returns the latest `limit` messages oldest-first (ORDER BY id DESC LIMIT + reverse).
    for i in 1..=5 {
        chat::post(&conn, &cards, None, &[], false, &format!("msg {i}")).unwrap();
    }
    let tail = chat::read(&conn, &chat::ReadOptions { limit: Some(2), ..Default::default() }).unwrap();
    let bodies: Vec<&str> = tail.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["msg 4", "msg 5"]);
    let tail_since = chat::read(&conn, &chat::ReadOptions { since: Some(3), limit: Some(10), ..Default::default() }).unwrap();
    let bodies: Vec<&str> = tail_since.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["msg 4", "msg 5"]);

    // --to "" and --to " , " are rejected instead of broadcasting to all.
    for bad in ["", " , "] {
        let args: Vec<String> = ["post", "--to", bad, "hello"].iter().map(|s| s.to_string()).collect();
        assert!(chat::cli(&conn, &cards, None, &args).is_err(), "expected error for --to {bad:?}");
    }

    // --text-file posts file contents and rejects combining with positional text.
    let note_path = dir.path().join("note.txt");
    std::fs::write(&note_path, "from text file").unwrap();
    let path_str = note_path.to_str().unwrap();
    let ok_args: Vec<String> = ["post", "--to", "1", "--text-file", path_str].iter().map(|s| s.to_string()).collect();
    let (out, _) = chat::cli(&conn, &cards, None, &ok_args).unwrap();
    assert!(out.contains("Posted chat #6"), "{out}");
    let last = chat::read(&conn, &chat::ReadOptions { limit: Some(1), ..Default::default() }).unwrap();
    assert_eq!(last[0].body, "from text file");
    assert_eq!(last[0].channel, "cards:1");

    let clash_args: Vec<String> = ["post", "--text-file", path_str, "extra"].iter().map(|s| s.to_string()).collect();
    assert!(chat::cli(&conn, &cards, None, &clash_args).is_err());

    // Plain-text read uses from_title helper without JSON round-trip.
    let read_args: Vec<String> = ["read", "--limit", "1"].iter().map(|s| s.to_string()).collect();
    let (plain, _) = chat::cli(&conn, &cards, None, &read_args).unwrap();
    assert_eq!(plain, "#6 the user -> 1: from text file");
}

#[test]
fn subagent_hooks_are_scoped_and_fail_open() {
    let roles = subagent_hooks::builtin_roles();
    let facts = vec![("branch".to_string(), "entomatica/5".to_string()), ("HEAD".to_string(), String::new())];
    let brief = subagent_hooks::subagent_brief(&json!({ "agent_type": "en-fixer" }), &roles, &facts).unwrap();
    let ctx = brief["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("branch: entomatica/5") && ctx.contains("HEAD: unknown") && ctx.contains("RESULT: "));
    assert!(subagent_hooks::subagent_brief(&json!({ "agent_type": "general-purpose" }), &roles, &facts).is_none());

    let gate = |msg: &str, active: bool| {
        subagent_hooks::receipt_gate(&json!({ "agent_type": "en-fixer", "last_assistant_message": msg, "stop_hook_active": active }), &roles)
    };
    assert!(gate("\nRESULT: fixed\nline", false).is_none());
    assert_eq!(gate("I fixed it", false).unwrap()["decision"], "block");
    assert!(gate(&format!("RESULT: x{}", "\nl".repeat(30)), false).is_some());
    assert!(gate("I fixed it", true).is_none());
    assert!(gate("", false).is_none());
    assert_eq!(subagent_hooks::run_hook("receipt-gate", "not json", &roles, &[]), "");

    let dir = scratch();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".entomatica")).unwrap();
    std::fs::write(home.join(".entomatica").join("agents.json"), r#"[{"name":"en-x","prefix":"OK: ","max_lines":3}]"#).unwrap();
    assert_eq!(subagent_hooks::load_roles(&home).unwrap()[0].name, "en-x");
    assert_eq!(subagent_hooks::load_roles(dir.path()).unwrap(), roles);

    let settings = subagent_hooks::scoped_settings("entomatica hook");
    assert_eq!(settings["hooks"]["SubagentStop"][0]["hooks"][0]["command"], "entomatica hook receipt-gate");
    for global in [".claude/settings.json", ".claude.json", ".codex/config.toml", ".gemini/settings.json", "x/../.claude/settings.json"] {
        let p = home.join(global);
        assert!(subagent_hooks::is_global_provider_config(&p, &home), "{global}");
        assert!(subagent_hooks::write_scoped_settings(&p, &home, &settings).is_err());
        assert!(!p.exists());
    }
    let card_settings = dir.path().join("state").join("cards").join("7").join("settings.json");
    subagent_hooks::write_scoped_settings(&card_settings, &home, &settings).unwrap();
    assert!(card_settings.exists());
}
