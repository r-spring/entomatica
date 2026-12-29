//! Focused integration tests for Wave 2 ui-setup-fts (`src/search_index.rs` and `src/setup.rs`).
//!
//! Uses `entomatica::{search_index, setup}` directly. Zero real providers, zero network calls,
//! temp dirs only.

use entomatica::{search_index, setup};
use rusqlite::Connection;
use search_index::{
    ensure_schema, ensure_schema_with_backend, format_hits_text, fts5_available, index_card,
    mark_deleted, record_tombstone, refs_in, search, sync_from_board_tables, tokenize, Backend,
    DoneCardDoc, SearchOptions,
};
use setup::{
    execute_park_plan, execute_sweep_plan, execute_sweep_plan_forced, format_compact_duration, format_live_heartbeat,
    format_status_line, park_plan, resolve_cli_alias, sanitize_remote_url, setup_workspace,
    sweep_plan, CliAlias, ConfirmAction, LiveHeartbeat, OrphanWorktree, ParkOptions, RemoteOutcome,
    StatusLineInput, SweepOptions, SweepPlan, TaskEntry,
};
use std::fs;
use std::path::Path;
use std::process::Command;

fn windowless_git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(dir);
    cmd
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = windowless_git(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

// ---- F181: FTS5 availability probe & ranked Done-card search -----------------------------------

#[test]
fn f181_fts5_availability_and_schema_selection() {
    let conn = Connection::open_in_memory().expect("in-memory sqlite");
    let has_fts5 = fts5_available(&conn);
    eprintln!("ENTOMATICA_FTS5_AVAILABLE={has_fts5}");
    let selected = ensure_schema(&conn).expect("ensure_schema");
    assert_eq!(
        selected,
        if has_fts5 {
            Backend::Fts5
        } else {
            Backend::InvertedBm25
        }
    );
}

fn sample_docs() -> Vec<DoneCardDoc> {
    vec![
        DoneCardDoc {
            task_id: 10,
            title: "Build F181 ranked Done-card search index".into(),
            prompt: "Add fast BM25 ranking over Done cards with SQLite FTS5 and tombstones.".into(),
            turns: vec!["Ensure camelCaseTokenizer splits file paths".into()],
            replies: vec!["Implemented done_index and FTS5 virtual table.".into()],
            files: vec!["src/search_index.rs".into(), "tests/setup_search.rs".into()],
            outcome: "merged".into(),
            provider: "claude".into(),
            commit_sha: Some("abc1234".into()),
            done_at: 1_766_000_100,
            deleted: false,
            deleted_at: None,
        },
        DoneCardDoc {
            task_id: 11,
            title: "Notification bell popover for F225".into(),
            prompt: "Add compact header bell button with 20-item ring buffer.".into(),
            turns: vec!["Skip per-card unread dots".into()],
            replies: vec!["Wired notifications.js and notifications.css.".into()],
            files: vec![
                "clients/vscode/media/board/notifications.js".into(),
                "clients/vscode/media/board/notifications.css".into(),
            ],
            outcome: "done".into(),
            provider: "codex".into(),
            commit_sha: None,
            done_at: 1_766_000_200,
            deleted: false,
            deleted_at: None,
        },
        DoneCardDoc {
            task_id: 12,
            title: "One-click workspace setup F126".into(),
            prompt: "Initialize git repository and optional remote without overwriting history.".into(),
            turns: vec!["Check search.exclude in .vscode/settings.json".into()],
            replies: vec!["Created setup_workspace helper in src/setup.rs.".into()],
            files: vec!["src/setup.rs".into()],
            outcome: "merged".into(),
            provider: "claude".into(),
            commit_sha: Some("def5678".into()),
            done_at: 1_766_000_300,
            deleted: false,
            deleted_at: None,
        },
        DoneCardDoc {
            task_id: 13,
            title: "Fix minor typo in README".into(),
            prompt: "Mention search and setup briefly in the readme.".into(),
            turns: vec![],
            replies: vec!["Updated README.md".into()],
            files: vec!["README.md".into()],
            outcome: "done".into(),
            provider: "grok".into(),
            commit_sha: None,
            done_at: 1_766_000_400,
            deleted: false,
            deleted_at: None,
        },
    ]
}

fn verify_ranking_and_tombstones(backend: Backend) {
    let conn = Connection::open_in_memory().expect("in-memory sqlite");
    let chosen = ensure_schema_with_backend(&conn, backend).expect("ensure_schema_with_backend");
    assert_eq!(chosen, backend);

    for doc in sample_docs() {
        let stamp = index_card(&conn, &doc, backend).expect("index_card");
        assert_eq!(stamp.len(), 16);
    }

    // 1. Title + prompt match outranks incidental body mention.
    let hits = search(&conn, "ranked search index", &SearchOptions::default(), backend)
        .expect("search ranked");
    assert!(!hits.is_empty(), "expected hits for {backend:?}");
    assert_eq!(hits[0].task_id, 10, "task 10 should rank #1 on {backend:?}");
    assert!(hits[0].score > 0.0);

    // 2. camelCase token inside follow-up turn matches.
    let turn_hits = search(&conn, "camelCaseTokenizer", &SearchOptions::default(), backend)
        .expect("search turn camelCase");
    assert_eq!(turn_hits.len(), 1);
    assert_eq!(turn_hits[0].task_id, 10);

    // 3. Reply text + file path match.
    let reply_hits = search(
        &conn,
        "notifications ring buffer",
        &SearchOptions::default(),
        backend,
    )
    .expect("search replies");
    assert_eq!(reply_hits[0].task_id, 11);

    // 4. Reference ID match (F126) and explicit #id boost.
    let ref_hits = search(&conn, "F126", &SearchOptions::default(), backend).expect("search ref");
    assert_eq!(ref_hits[0].task_id, 12);
    assert!(ref_hits[0].matched_ids.contains(&"F126".to_owned()));

    let by_id = search(&conn, "#11", &SearchOptions::default(), backend).expect("search #id");
    assert_eq!(by_id[0].task_id, 11);
    assert!(by_id[0].matched_ids.contains(&"#11".to_owned()));

    // 5. File filter boost works even with empty text query.
    let file_opts = SearchOptions {
        files: vec!["src/setup.rs".into()],
        ..SearchOptions::default()
    };
    let file_hits = search(&conn, "", &file_opts, backend).expect("search file only");
    assert_eq!(file_hits[0].task_id, 12);
    assert_eq!(file_hits[0].matched_files, vec!["src/setup.rs".to_owned()]);

    // 6. Lightweight tombstone survival after task deletion.
    assert!(mark_deleted(&conn, 10, 1_766_001_000).expect("mark_deleted"));
    let tomb_hits = search(&conn, "tombstones FTS5", &SearchOptions::default(), backend)
        .expect("search tombstone");
    assert_eq!(tomb_hits[0].task_id, 10);
    assert!(tomb_hits[0].deleted);
    assert_eq!(tomb_hits[0].deleted_at, Some(1_766_001_000));
    let formatted = format_hits_text(&tomb_hits);
    assert!(formatted.contains("[archived tombstone]"));

    // 7. Respects include_deleted: false when explicitly excluded.
    let active_only = SearchOptions {
        include_deleted: false,
        ..SearchOptions::default()
    };
    let no_tomb = search(&conn, "tombstones FTS5", &active_only, backend).expect("exclude deleted");
    assert!(no_tomb.iter().all(|h| h.task_id != 10));

    // 8. Direct record_tombstone works for a task deleted before indexing.
    let pre_deleted = DoneCardDoc {
        task_id: 99,
        title: "Deleted telemetry cleanup FR-99".into(),
        prompt: "Remove obsolete telemetry exporter".into(),
        files: vec!["src/telemetry.rs".into()],
        outcome: "discarded".into(),
        done_at: 1_766_000_999,
        ..DoneCardDoc::default()
    };
    record_tombstone(&conn, &pre_deleted, 1_766_002_000, backend).expect("record_tombstone");
    let found_99 = search(&conn, "FR-99 telemetry", &SearchOptions::default(), backend)
        .expect("search recorded tombstone");
    assert_eq!(found_99[0].task_id, 99);
    assert!(found_99[0].deleted);
}

#[test]
fn f181_ranked_search_and_tombstones_both_backends() {
    // Always verify pure-Rust SQLite BM25 inverted index.
    verify_ranking_and_tombstones(Backend::InvertedBm25);

    // Also verify native SQLite FTS5 when compiled into rusqlite bundled.
    let probe = Connection::open_in_memory().expect("probe sqlite");
    if fts5_available(&probe) {
        verify_ranking_and_tombstones(Backend::Fts5);
    }

    // Sanity check tokenizer and reference extractor.
    let tokens = tokenize("cardIndex/src/SearchEngine.rs F181");
    assert!(tokens.iter().any(|(s, _)| s == "search"));
    assert!(tokens.iter().any(|(s, _)| s == "engin"));
    assert_eq!(refs_in("Fixes F181 and FR-05 in UI-019"), vec!["F181", "FR-05", "UI-019"]);
}

#[test]
fn f181_sync_from_board_tables_backfills_and_preserves_tombstones() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Use setup_workspace to create a real Entomatica-schema board DB!
    let report = setup_workspace(dir.path(), None, true).expect("setup_workspace");
    assert!(report.board_initialized);

    let db_path = dir.path().join(".entomatica").join("board.sqlite3");
    let conn = Connection::open(&db_path).expect("open board db");
    let backend = ensure_schema(&conn).expect("ensure_schema");

    conn.execute(
        "INSERT INTO tasks (id, title, isolated, state, prompt, provider, updated)
         VALUES (1, 'Migrate cache warmth chip', 1, 'done', 'Show 5-minute cache warmth on review cards', 'claude', 1766000500)",
        [],
    )
    .expect("insert task 1");
    conn.execute(
        "INSERT INTO turns (task, attempt, prompt, reply) VALUES (1, 1, 'Add tooltip', 'Added passive 5-minute tooltip')",
        [],
    )
    .expect("insert turn");
    conn.execute(
        "INSERT INTO facts (task, key, value) VALUES (1, 'activity', '{\"files\":[\"clients/vscode/media/board/card-parts.js\"]}')",
        [],
    )
    .expect("insert activity fact");
    conn.execute(
        "INSERT INTO events (task, kind, data) VALUES (1, 'finish', 'merged into main at 1234abcd')",
        [],
    )
    .expect("insert finish event");

    let first_sync = sync_from_board_tables(&conn, 1_766_000_600, backend).expect("first sync");
    assert_eq!(first_sync.indexed, 1);
    assert_eq!(first_sync.tombstoned, 0);

    // Re-syncing unchanged data must skip re-indexing via stored stamp.
    let noop_sync = sync_from_board_tables(&conn, 1_766_000_700, backend).expect("noop sync");
    assert_eq!(noop_sync.indexed, 0);
    assert_eq!(noop_sync.tombstoned, 0);
    assert_eq!(noop_sync.total, 1);

    // A task that is open again is not among the done ones, and is again once it is done.
    for (state, found) in [("queued", 0), ("done", 1)] {
        conn.execute("UPDATE tasks SET state = ?1 WHERE id = 1", [state]).expect("change state");
        sync_from_board_tables(&conn, 1_766_000_800, backend).expect("sync");
        let hits = search(&conn, "cache warmth tooltip", &SearchOptions::default(), backend).expect("search");
        assert_eq!(hits.iter().filter(|h| !h.deleted).count(), found, "{state}");
    }

    // Delete task 1 from `tasks` table, then re-sync: index entry must survive as a tombstone!
    conn.execute("DELETE FROM tasks WHERE id = 1", [])
        .expect("delete task 1");
    let second_sync = sync_from_board_tables(&conn, 1_766_000_900, backend).expect("second sync");
    assert_eq!(second_sync.tombstoned, 1);
    assert_eq!(second_sync.total, 1);

    let hits = search(&conn, "cache warmth tooltip", &SearchOptions::default(), backend)
        .expect("search after delete");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].task_id, 1);
    assert_eq!(hits[0].outcome, "merged");
    assert_eq!(hits[0].commit_sha.as_deref(), Some("1234abcd"));
    assert!(hits[0].deleted);
    assert_eq!(
        hits[0].files,
        vec!["clients/vscode/media/board/card-parts.js".to_owned()]
    );
}

#[test]
fn f181_fts5_tombstones_beyond_pool_limit_do_not_hide_live_match() {
    let conn = Connection::open_in_memory().expect("in-memory sqlite");
    if !fts5_available(&conn) {
        return;
    }
    ensure_schema_with_backend(&conn, Backend::Fts5).expect("fts5 schema");

    // Insert 60 highly matching tombstones (exceeding the minimum 50-row pool_limit).
    for id in 1..=60 {
        let doc = DoneCardDoc {
            task_id: id,
            title: "widget widget widget".into(),
            prompt: "widget widget".into(),
            outcome: "discarded".into(),
            done_at: 1_766_000_000 + i64::from(id),
            deleted: true,
            deleted_at: Some(1_766_001_000),
            ..DoneCardDoc::default()
        };
        index_card(&conn, &doc, Backend::Fts5).expect("index tombstone");
    }

    // Insert 1 live card with a weaker match on the same term.
    let live = DoneCardDoc {
        task_id: 999,
        title: "Minor note".into(),
        prompt: "Long unrelated context mentioning widget once at the end.".into(),
        outcome: "done".into(),
        done_at: 1_766_002_000,
        ..DoneCardDoc::default()
    };
    index_card(&conn, &live, Backend::Fts5).expect("index live");

    let hits = search(
        &conn,
        "widget",
        &SearchOptions {
            limit: 5,
            include_deleted: false,
            ..SearchOptions::default()
        },
        Backend::Fts5,
    )
    .expect("search live only");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].task_id, 999);
    assert!(!hits[0].deleted);
}

#[test]
fn f181_inverted_bm25_excludes_tombstones_from_avg_len() {
    let conn = Connection::open_in_memory().expect("in-memory sqlite");
    ensure_schema_with_backend(&conn, Backend::InvertedBm25).expect("inverted schema");

    // Live doc with short body matching "alpha".
    let live = DoneCardDoc {
        task_id: 1,
        title: "alpha".into(),
        prompt: "alpha".into(),
        done_at: 1_766_000_100,
        ..DoneCardDoc::default()
    };
    index_card(&conn, &live, Backend::InvertedBm25).expect("index live");

    let baseline = search(
        &conn,
        "alpha",
        &SearchOptions {
            include_deleted: false,
            ..SearchOptions::default()
        },
        Backend::InvertedBm25,
    )
    .expect("baseline search");
    assert_eq!(baseline.len(), 1);

    // Add a huge tombstone that would skew avg_len downward/upward if included.
    let huge_prompt = vec!["filler"; 500].join(" ");
    let tomb = DoneCardDoc {
        task_id: 2,
        title: "huge".into(),
        prompt: huge_prompt,
        done_at: 1_766_000_200,
        deleted: true,
        deleted_at: Some(1_766_001_000),
        ..DoneCardDoc::default()
    };
    index_card(&conn, &tomb, Backend::InvertedBm25).expect("index huge tombstone");

    let after = search(
        &conn,
        "alpha",
        &SearchOptions {
            include_deleted: false,
            ..SearchOptions::default()
        },
        Backend::InvertedBm25,
    )
    .expect("after tombstone search");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].score, baseline[0].score);
}

// ---- F126: One-click workspace setup ------------------------------------------------------------

#[test]
fn f126_setup_workspace_initializes_safely_and_never_overwrites_existing_remote_or_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let remote_a = "https://example.com/org/first-repo.git";
    let remote_b = "https://example.com/org/second-repo.git";

    // Reject dangerous flag-like remote URLs.
    assert!(sanitize_remote_url("--upload-pack=evil").is_err());
    assert!(sanitize_remote_url("https://example.com/ok\nnewline").is_err());

    // First run on fresh folder: creates .code-workspace, search.exclude, git init main, remote, board.
    let r1 = setup_workspace(dir.path(), Some(remote_a), true).expect("first setup");
    assert!(r1.created_workspace_file);
    assert!(r1.updated_search_exclude);
    assert!(r1.git_initialized);
    assert!(!r1.existing_git_repo);
    assert_eq!(r1.remote, RemoteOutcome::Added(remote_a.to_owned()));
    assert!(r1.board_initialized);
    assert!(dir.path().join(".git").exists());
    assert!(dir.path().join(".entomatica").join("board.sqlite3").exists());
    assert_eq!(run_git(dir.path(), &["remote", "get-url", "origin"]), remote_a);

    // Create a commit in the repo so we can verify history is untouched on re-run.
    fs::write(dir.path().join("hello.txt"), "world\n").expect("write hello");
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    run_git(dir.path(), &["add", "hello.txt"]);
    run_git(dir.path(), &["commit", "-m", "Initial test commit"]);
    let head_before = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Second run with a DIFFERENT remote URL: must keep existing history, board, workspace, and remote!
    let r2 = setup_workspace(dir.path(), Some(remote_b), true).expect("second setup");
    assert!(!r2.created_workspace_file);
    assert!(!r2.updated_search_exclude);
    assert!(!r2.git_initialized);
    assert!(r2.existing_git_repo);
    assert_eq!(r2.remote, RemoteOutcome::KeptExisting(remote_a.to_owned()));
    assert!(!r2.board_initialized);
    assert!(r2.existing_board);
    assert_eq!(run_git(dir.path(), &["remote", "get-url", "origin"]), remote_a);
    assert_eq!(run_git(dir.path(), &["rev-parse", "HEAD"]), head_before);
}

// ---- F225: Explicit-confirmation Park & Sweep plans ---------------------------------------------

#[test]
fn f225_park_plan_enumerates_and_blocks_without_matching_confirmation() {
    let tasks = vec![
        TaskEntry {
            id: 1,
            title: "Active feature".into(),
            state: "running".into(),
            group: "running".into(),
            place: "held".into(),
            pid: Some(4242),
            ..TaskEntry::default()
        },
        TaskEntry {
            id: 2,
            title: "Needs approval".into(),
            state: "review".into(),
            group: "needs-input".into(),
            place: "panel".into(),
            ..TaskEntry::default()
        },
        TaskEntry {
            id: 3,
            title: "Currently finishing".into(),
            state: "running".into(),
            group: "running".into(),
            completing: true,
            ..TaskEntry::default()
        },
        TaskEntry {
            id: 4,
            title: "Adopted external".into(),
            state: "running".into(),
            group: "running".into(),
            adopted: true,
            ..TaskEntry::default()
        },
        TaskEntry {
            id: 5,
            title: "Already done".into(),
            state: "done".into(),
            group: "done".into(),
            ..TaskEntry::default()
        },
    ];

    let plan = park_plan(&tasks, &ParkOptions::default());
    assert_eq!(plan.to_park.len(), 2);
    assert_eq!(plan.to_park[0].id, 1);
    assert_eq!(plan.to_park[1].id, 2);
    assert_eq!(plan.skipped.len(), 2);
    assert!(plan.summary_text().contains("Nothing has been stopped yet"));

    // Unconfirmed attempt MUST fail and stop zero tasks.
    let mut stopped = Vec::new();
    let denied = execute_park_plan(
        &plan,
        &ConfirmAction {
            confirmed: false,
            token: plan.confirmation_token.clone(),
            allow_unmerged_branches: false,
        },
        |c| {
            stopped.push(c.id);
            Ok(())
        },
    );
    assert!(denied.is_err());
    assert!(stopped.is_empty());

    // Wrong token MUST fail and stop zero tasks.
    let bad_token = execute_park_plan(&plan, &ConfirmAction::yes("deadbeef00000000"), |c| {
        stopped.push(c.id);
        Ok(())
    });
    assert!(bad_token.is_err());
    assert!(stopped.is_empty());

    // Explicit matching confirmation executes the exact enumerated list.
    let ok = execute_park_plan(&plan, &ConfirmAction::yes(&plan.confirmation_token), |c| {
        stopped.push(c.id);
        Ok(())
    })
    .expect("confirmed park");
    assert_eq!(ok.parked_ids, vec![1, 2]);
    assert_eq!(stopped, vec![1, 2]);
}

#[test]
fn f225_sweep_plan_enumerates_orphans_and_requires_confirmation() {
    let dir = tempfile::tempdir().expect("tempdir");
    setup_workspace(dir.path(), None, true).expect("setup");

    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("README.md"), "repo\n").expect("write readme");
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-m", "base"]);

    // Create 3 task branches:
    // - entomatica/1 (owned by active task 1 -> MUST NOT be listed)
    // - entomatica/2 (merged orphan -> listed as merged)
    // - entomatica/3 (unmerged orphan -> listed as unmerged, skipped unless allow_unmerged_branches)
    run_git(dir.path(), &["branch", "entomatica/1"]);
    run_git(dir.path(), &["branch", "entomatica/2"]);
    run_git(dir.path(), &["checkout", "-b", "entomatica/3"]);
    fs::write(dir.path().join("unmerged.txt"), "keep me\n").expect("write unmerged");
    run_git(dir.path(), &["add", "unmerged.txt"]);
    run_git(dir.path(), &["commit", "-m", "unmerged commit"]);
    run_git(dir.path(), &["checkout", "main"]);

    // Create 2 worktree folders under .entomatica/worktrees/: one owned by task 1, one orphan.
    let wt_active = dir.path().join(".entomatica").join("worktrees").join("1");
    let wt_orphan = dir.path().join(".entomatica").join("worktrees").join("orphan-77");
    fs::create_dir_all(&wt_active).expect("mkdir active wt");
    fs::create_dir_all(&wt_orphan).expect("mkdir orphan wt");
    fs::write(wt_orphan.join("leftover.txt"), "hello orphan").expect("write orphan file");

    let tasks = vec![
        TaskEntry {
            id: 1,
            title: "Active isolated task".into(),
            state: "running".into(),
            isolated: true,
            worktree: Some(wt_active.clone()),
            branch: Some("entomatica/1".into()),
            ..TaskEntry::default()
        },
        TaskEntry {
            id: 4,
            title: "Stale review card".into(),
            state: "review".into(),
            group: "review".into(),
            updated_at: 1_000,
            ..TaskEntry::default()
        },
    ];

    let plan = sweep_plan(
        dir.path(),
        &tasks,
        &SweepOptions {
            now_secs: 1_000 + 8 * 86_400,
            stale_secs: 7 * 86_400,
        },
    )
    .expect("sweep_plan");

    assert_eq!(plan.orphan_worktrees.len(), 1);
    assert_eq!(plan.orphan_worktrees[0].name, "orphan-77");
    assert_eq!(plan.orphan_worktrees[0].bytes, 12);
    assert_eq!(plan.orphan_branches.len(), 2);
    assert!(plan
        .orphan_branches
        .iter()
        .any(|b| b.name == "entomatica/2" && b.merged_into_head));
    assert!(plan
        .orphan_branches
        .iter()
        .any(|b| b.name == "entomatica/3" && !b.merged_into_head));
    assert_eq!(plan.dead_tasks.len(), 1);
    assert_eq!(plan.dead_tasks[0].id, 4);

    // Nothing touched before explicit confirmation!
    assert!(wt_orphan.exists());
    assert!(wt_active.exists());

    // Unconfirmed execution MUST be refused and leave everything intact.
    let refused = execute_sweep_plan(dir.path(), &plan, &ConfirmAction::default());
    assert!(refused.is_err());
    assert!(wt_orphan.exists());

    // Unforced confirmed execution refuses dirty unregistered folder (WP-09) while deleting merged branch.
    let refused_dirty = execute_sweep_plan(
        dir.path(),
        &plan,
        &ConfirmAction::yes(&plan.confirmation_token),
    )
    .expect("confirmed sweep keeps dirty orphan");
    assert!(refused_dirty.removed_worktrees.is_empty());
    assert_eq!(refused_dirty.deleted_branches, vec!["entomatica/2".to_owned()]);
    assert_eq!(
        refused_dirty.skipped_unmerged_branches,
        vec!["entomatica/3".to_owned()]
    );
    assert!(wt_orphan.exists());

    // Forced confirmed execution removes orphan worktree, preserves active + unmerged branch!
    let plan2 = sweep_plan(dir.path(), &tasks, &SweepOptions::default())
        .expect("sweep_plan after unforced");
    let exec = execute_sweep_plan_forced(
        dir.path(),
        &plan2,
        &ConfirmAction::yes(&plan2.confirmation_token),
        true,
    )
    .expect("confirmed forced sweep");
    assert_eq!(exec.removed_worktrees, vec![wt_orphan.clone()]);
    assert!(!wt_orphan.exists());
    assert!(wt_active.exists());
    let remaining = run_git(dir.path(), &["branch", "--format=%(refname:short)"]);
    assert!(remaining.lines().any(|l| l == "entomatica/1"));
    assert!(remaining.lines().any(|l| l == "entomatica/3"));
    assert!(!remaining.lines().any(|l| l == "entomatica/2"));

    // A worktree git knows, with work that is not committed, is kept; without any, it goes.
    let wt_real = dir.path().join(".entomatica").join("worktrees").join("88");
    run_git(dir.path(), &["worktree", "add", "-b", "side", &wt_real.to_string_lossy()]);
    fs::write(wt_real.join("draft.txt"), "not committed").expect("write draft");
    let sweep = || {
        let plan = sweep_plan(dir.path(), &tasks, &SweepOptions::default()).expect("sweep_plan");
        execute_sweep_plan(dir.path(), &plan, &ConfirmAction::yes(&plan.confirmation_token)).expect("sweep")
    };
    let kept = sweep();
    assert!(kept.removed_worktrees.is_empty() && wt_real.join("draft.txt").exists());
    assert!(kept.summary_text().contains("which git would not remove"), "{}", kept.summary_text());
    fs::remove_file(wt_real.join("draft.txt")).expect("remove draft");
    // What a junction in it leads to stays.
    #[cfg(windows)]
    let shared = {
        let shared = dir.path().join("shared");
        fs::create_dir_all(&shared).expect("mkdir shared");
        fs::write(shared.join("kept.txt"), "kept").expect("write shared");
        fs::write(dir.path().join(".git/info/exclude"), "linked\n").expect("write exclude");
        let made = Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(wt_real.join("linked")).arg(&shared).output().expect("mklink");
        assert!(made.status.success(), "{made:?}");
        shared
    };
    assert_eq!(sweep().removed_worktrees.len(), 1);
    assert!(!wt_real.exists());
    #[cfg(windows)]
    assert_eq!(fs::read_to_string(shared.join("kept.txt")).expect("the junction's target"), "kept");
}

// ---- F70 / F187: Status-line formatter & CLI aliases --------------------------------------------

#[test]
fn f70_f187_status_line_and_cli_aliases() {
    let line = format_status_line(
        &StatusLineInput {
            id: 7,
            title: "Wire FTS5 search index".into(),
            state: "running".into(),
            group: "running".into(),
            since: 1_766_000_000,
            checks: Some("passed".into()),
            asks: Some(false),
            quiet_minutes: Some(3),
            repeating: None,
            doing: Some("cargo test --test setup_search".into()),
            last_reply: Some("All search tests green\nExtra second line".into()),
            chips: vec!["held".into(), "worktree".into()],
        },
        1_766_000_300,
    );
    assert!(line.starts_with("#7   "));
    assert!(line.contains("running"));
    assert!(line.contains("5m"));
    assert!(line.contains("checks:passed"));
    assert!(line.contains("asks:no"));
    assert!(line.contains("quiet:3m"));
    assert!(line.contains("doing:\"cargo test --test setup_search\""));
    assert!(line.contains("[held, worktree]"));
    assert!(line.contains("\"Wire FTS5 search index\""));
    assert!(line.contains("last:\"All search tests green\""));
    assert!(!line.contains("Extra second line"));

    assert_eq!(format_compact_duration(42), "42s");
    assert_eq!(format_compact_duration(252), "4m12s");
    assert_eq!(format_compact_duration(3_900), "1h5m");
    let hb = format_live_heartbeat(
        &LiveHeartbeat {
            cmd_started_at: Some(1_000),
            last_output_at: Some(1_249),
            subagents_done: 2,
            subagents_total: 5,
        },
        1_252,
    );
    assert_eq!(hb, "cmd 4m12s · output 3s ago · 2/5 subagents");

    assert_eq!(
        resolve_cli_alias("focus", &["#7".into()]).expect("focus alias"),
        Some(CliAlias::Focus { id: 7 })
    );
    assert_eq!(
        resolve_cli_alias("rename", &["7".into(), "--title".into(), "New name".into()])
            .expect("rename alias"),
        Some(CliAlias::Rename {
            id: 7,
            title: "New name".into()
        })
    );
    assert!(resolve_cli_alias("rename", &["7".into(), "--bad".into(), "value".into()]).is_err());
    assert_eq!(
        resolve_cli_alias("rename", &["7".into(), "--".into(), "--literal".into()])
            .expect("rename literal dash"),
        Some(CliAlias::Rename {
            id: 7,
            title: "--literal".into()
        })
    );
    assert_eq!(
        resolve_cli_alias("status-line", &["--json".into()]).expect("status-line alias"),
        Some(CliAlias::StatusLine {
            id: None,
            json: true
        })
    );
    assert_eq!(
        resolve_cli_alias("list", &[]).expect("unknown verb"),
        None
    );
}

#[test]
fn f225_park_plan_token_changes_on_place_and_session() {
    let base = TaskEntry {
        id: 1,
        title: "Active".into(),
        state: "running".into(),
        group: "running".into(),
        place: "panel".into(),
        pid: Some(1234),
        session: "sess-a".into(),
        ..TaskEntry::default()
    };
    let p_base = park_plan(std::slice::from_ref(&base), &ParkOptions::default());

    let mut moved = base.clone();
    moved.place = "held".into();
    let p_place = park_plan(&[moved], &ParkOptions::default());
    assert_ne!(p_base.confirmation_token, p_place.confirmation_token);

    let mut re_sess = base;
    re_sess.session = "sess-b".into();
    let p_sess = park_plan(&[re_sess], &ParkOptions::default());
    assert_ne!(p_base.confirmation_token, p_sess.confirmation_token);
}

#[test]
fn f225_sweep_removes_only_the_empty_folder_of_a_finished_task() {
    let dir = tempfile::tempdir().expect("tempdir");
    setup_workspace(dir.path(), None, true).expect("setup");
    let root = dir.path().join(".entomatica").join("worktrees");
    let task = |id: u32, state: &str| {
        fs::create_dir_all(root.join(id.to_string())).expect("mkdir wt");
        TaskEntry { id, title: format!("Task {id}"), state: state.into(), isolated: true, worktree: Some(root.join(id.to_string())), ..TaskEntry::default() }
    };
    let tasks = [task(20, "done"), task(21, "done"), task(22, "review")];
    fs::write(root.join("21").join("notes.txt"), "keep").expect("write notes");

    let plan = sweep_plan(dir.path(), &tasks, &SweepOptions::default()).expect("sweep_plan");
    let names: Vec<&str> = plan.orphan_worktrees.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["20"]);

    let out = execute_sweep_plan(dir.path(), &plan, &ConfirmAction::yes(&plan.confirmation_token)).expect("sweep");
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    assert!(!root.join("20").exists() && root.join("21").join("notes.txt").exists() && root.join("22").exists());
}

#[test]
fn f225_sweep_plan_keeps_done_task_and_refuses_symlinks() {
    let dir = tempfile::tempdir().expect("tempdir");
    setup_workspace(dir.path(), None, true).expect("setup");

    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("README.md"), "repo\n").expect("write readme");
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-m", "base"]);

    let wt_done = dir.path().join(".entomatica").join("worktrees").join("10");
    let wt_target = dir.path().join("outside-active");
    let wt_link = dir.path().join(".entomatica").join("worktrees").join("link-to-active");
    fs::create_dir_all(&wt_done).expect("mkdir done wt");
    fs::write(wt_done.join("kept.txt"), "kept with the task").expect("write done file");
    fs::create_dir_all(&wt_target).expect("mkdir target");
    fs::write(wt_target.join("keep.txt"), "do not delete").expect("write keep");
    run_git(dir.path(), &["branch", "entomatica/10"]);

    #[cfg(unix)]
    let made_link = std::os::unix::fs::symlink(&wt_target, &wt_link).is_ok();
    #[cfg(windows)]
    let made_link = std::os::windows::fs::symlink_dir(&wt_target, &wt_link).is_ok()
        || Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&wt_link)
            .arg(&wt_target)
            .output()
            .is_ok_and(|o| o.status.success());

    let tasks = vec![TaskEntry {
        id: 10,
        title: "Recently finished".into(),
        state: "done".into(),
        isolated: true,
        worktree: Some(wt_done.clone()),
        branch: Some("entomatica/10".into()),
        ..TaskEntry::default()
    }];

    let plan = sweep_plan(dir.path(), &tasks, &SweepOptions::default()).expect("sweep_plan");
    assert!(
        plan.orphan_worktrees.is_empty(),
        "done task worktree and symlink must not be listed as orphans: {:?}",
        plan.orphan_worktrees
    );
    assert!(
        plan.orphan_branches.is_empty(),
        "done task branch must not be listed as orphan: {:?}",
        plan.orphan_branches
    );

    if made_link {
        let crafted = SweepPlan {
            orphan_worktrees: vec![OrphanWorktree {
                name: "link-to-active".into(),
                path: wt_link.clone(),
                bytes: 0,
                reason: "crafted".into(),
            }],
            orphan_branches: vec![],
            dead_tasks: vec![],
            total_worktree_bytes: 0,
            confirmation_token: "crafted-token".into(),
        };
        let exec = execute_sweep_plan(
            dir.path(),
            &crafted,
            &ConfirmAction::yes("crafted-token"),
        )
        .expect("execute crafted sweep");
        assert!(exec.removed_worktrees.is_empty());
        assert!(!exec.errors.is_empty());
        assert!(wt_target.join("keep.txt").exists());
    }
}

#[test]
fn board_schema_autoincrement_never_reuses_deleted_high_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report = setup_workspace(dir.path(), None, true).expect("setup_workspace");
    assert!(report.board_initialized);

    let db_path = dir.path().join(".entomatica").join("board.sqlite3");
    let conn = Connection::open(&db_path).expect("open board db");

    // Hot lookup indexes from shared BOARD_SCHEMA must be present on setup-initialized boards.
    for idx in [
        "by_state",
        "events_by_task",
        "turns_by_task",
        "tasks_by_parent",
        "notes_by_task_seen",
        "tasks_by_session",
        "runs_open_by_task",
    ] {
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1",
                [idx],
                |r| r.get(0),
            )
            .expect("check index");
        assert_eq!(found, 1, "expected index {idx} on fresh board");
    }

    // Insert a high-ID task, delete it, then insert a task without an explicit ID.
    conn.execute(
        "INSERT INTO tasks (id, title, isolated, state) VALUES (42, 'High ID task', 0, 'queued')",
        [],
    )
    .expect("insert task 42");
    conn.execute("DELETE FROM tasks WHERE id = 42", [])
        .expect("delete task 42");
    conn.execute(
        "INSERT INTO tasks (title, isolated, state) VALUES ('Next task', 0, 'queued')",
        [],
    )
    .expect("insert next task");

    let new_id: i64 = conn
        .query_row("SELECT id FROM tasks WHERE title = 'Next task'", [], |r| r.get(0))
        .expect("query new task id");
    assert!(
        new_id > 42,
        "AUTOINCREMENT must not reuse deleted high ID 42, got {new_id}"
    );
}
