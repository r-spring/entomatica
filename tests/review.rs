//! Reviewing a task's diff (F227, F216, F169), checked on its own: `src/review.rs` is included by
//! its path and run against a throwaway git repository. No board, provider, network or editor.
#![allow(dead_code)]

use entomatica::review::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(prefix: &str) -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE"] {
        cmd.env_remove(key);
    }
    let out = cmd
        .current_dir(cwd)
        .args(["-c", "user.name=Review Test", "-c", "user.email=review@example.com"])
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
}

// A project on `main` with one commit, and a task folder on `entomatica/1` with one more.
fn repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = scratch("review-");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q"]);
    git(&project, &["checkout", "-q", "-b", "main"]);
    write(&project, "a.txt", "one\ntwo\nthree\n");
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "start"]);
    let folder = tmp.path().join("wt1");
    git(&project, &["worktree", "add", "-q", "-b", "entomatica/1", folder.to_str().unwrap()]);
    write(&folder, "a.txt", "one\nTWO\nthree\n");
    git(&folder, &["commit", "-q", "-am", "edit a"]);
    (tmp, project, folder)
}

#[test]
fn state_round_trips_and_validates_notes() {
    let mut state = ReviewState::from_fact(None).unwrap();
    assert_eq!(state, ReviewState::default());
    let note = state.add_note(".\\src\\a.rs", 4, Side::New, "  Check this.  ", 7).unwrap().clone();
    assert_eq!((note.id, note.file.as_str(), note.body.as_str()), (1, "src/a.rs", "Check this."));
    state.add_note("b.rs", 2, Side::parse("old").unwrap(), "Gone?", 8).unwrap();
    assert!(state.remove_note(1));
    assert!(!state.remove_note(1));
    // A removed note's id is not given out again.
    assert_eq!(state.add_note("c.rs", 1, Side::New, "x", 9).unwrap().id, 3);

    let fact = state.to_fact().unwrap();
    let value: serde_json::Value = serde_json::from_str(&fact).unwrap();
    assert_eq!(value["notes"][0]["side"], json!("old"));
    assert_eq!(value["notes"][0]["created_at"], json!(8));
    assert_eq!(ReviewState::from_fact(Some(&fact)).unwrap(), state);

    for (file, line, body) in [("", 1, "x"), ("/etc/x", 1, "x"), ("C:/x", 1, "x"), ("../x", 1, "x"), ("a", 0, "x"), ("a", 1, "  ")] {
        assert!(state.add_note(file, line, Side::New, body, 0).is_err(), "{file:?} {line} {body:?}");
    }
    assert!(state.add_note("a", 1, Side::New, &"x".repeat(NOTE_CAP + 1), 0).is_err());
    assert!(Side::parse("middle").is_err());
    assert!(ReviewState::from_fact(Some("{not json")).is_err());
    assert!(state.mark("abc", None, 0).is_err());

    state.clear();
    assert!(state.notes.is_empty() && state.rev.is_none());
    assert_eq!(state.add_note("d.rs", 1, Side::New, "y", 0).unwrap().id, 4);
}

#[test]
fn since_my_last_review_follows_marks_local_edits_and_rewritten_bases() {
    let (_tmp, project, folder) = repo();
    let mut state = ReviewState::default();

    let first = review_since_last(&project, Some(&folder), "main", "entomatica/1", &state).unwrap();
    assert!(!first.incremental);
    assert!(first.label.starts_with("First review"));
    assert_eq!(Some(first.from.clone()), first.base);
    assert_eq!((first.files.len(), first.added, first.removed), (1, 1, 1));
    assert_eq!(first.files[0].path, "a.txt");
    assert!(first.clean && !first.truncated);
    assert_eq!(diff_line(&first.patch, "a.txt", 2, Side::New), Some("+TWO"));
    assert_eq!(diff_line(&first.patch, "a.txt", 2, Side::Old), Some("-two"));
    assert_eq!(diff_line(&first.patch, "a.txt", 3, Side::New), Some(" three"));
    assert_eq!(diff_line(&first.patch, "b.txt", 2, Side::New), None);
    assert!(!ReviewState::is_marked(r#"{"notes":[{"id":1,"file":"a","line":1,"side":"new","body":"the \"head\" line","created_at":1}]}"#));
    mark_reviewed(&mut state, &first, 100).unwrap();
    assert!(ReviewState::is_marked(&state.to_fact().unwrap()));
    assert_eq!(state.rev.as_deref(), Some(first.head.as_str()));

    // A follow-up commit shows only itself.
    write(&folder, "b.txt", "new file\n");
    git(&folder, &["add", "b.txt"]);
    git(&folder, &["commit", "-q", "-m", "add b"]);
    let second = review_since_last(&project, Some(&folder), "main", "entomatica/1", &state).unwrap();
    assert!(second.incremental);
    assert_eq!(second.label, "Since my last review");
    assert_eq!(second.from, first.head);
    let paths: Vec<_> = second.files.iter().map(|f| (f.path.as_str(), f.state.as_str())).collect();
    assert_eq!(paths, [("b.txt", "A")]);

    // Local edits are listed apart and block Mark reviewed.
    write(&folder, "a.txt", "one\nTWO\nthree\nfour\n");
    write(&folder, "scratch.txt", "untracked\n");
    let local = review_since_last(&project, Some(&folder), "main", "entomatica/1", &state).unwrap();
    assert!(!local.clean);
    assert!(local.local.iter().any(|e| e.state == "??" && e.path == "scratch.txt"));
    assert!(local.local_patch.contains("+four"));
    assert!(mark_reviewed(&mut state.clone(), &local, 1).is_err());
    git(&folder, &["checkout", "--", "a.txt"]);
    std::fs::remove_file(folder.join("scratch.txt")).unwrap();

    // A moved base shows the full branch again.
    write(&project, "c.txt", "main moved\n");
    git(&project, &["add", "c.txt"]);
    git(&project, &["commit", "-q", "-m", "main moves"]);
    git(&folder, &["rebase", "-q", "main"]);
    let rebased = review_since_last(&project, Some(&folder), "main", "entomatica/1", &state).unwrap();
    assert!(!rebased.incremental);
    assert!(rebased.label.starts_with("Base changed"));
    assert_eq!(rebased.files.len(), 2);

    // A folder on another branch is refused, and the plain two-revision diff still works.
    assert!(review_since_last(&project, Some(&folder), "main", "entomatica/2", &state).is_err());
    let plain = diff_since_last(&project, "main", "entomatica/1").unwrap();
    assert_eq!(plain.files.len(), 2);
}

#[test]
fn notes_send_with_excerpts_and_refuse_stale_or_long_batches() {
    let (_tmp, project, folder) = repo();
    let summary = review_since_last(&project, Some(&folder), "main", "entomatica/1", &ReviewState::default()).unwrap();
    let mut state = ReviewState::default();
    assert!(format_notes_for_send(&state.notes, Some(&summary)).is_err());

    state.add_note("a.txt", 2, Side::New, "Why upper case?", 1).unwrap();
    state.add_note("a.txt", 2, Side::Old, "The old line was fine.", 2).unwrap();
    let text = format_notes_for_send(&state.notes, Some(&summary)).unwrap();
    assert!(text.contains("nothing has been approved"));
    assert!(text.contains("1. a.txt L2 (new)\n> +TWO\nWhy upper case?"));
    assert!(text.contains("2. a.txt L2 (old)\n> -two\nThe old line was fine."));
    assert!(text.contains(&format!("Reviewed range: {}", &summary.from[..10])));

    state.add_note("a.txt", 99, Side::New, "Not in the diff", 3).unwrap();
    let stale = format_notes_for_send(&state.notes, Some(&summary)).unwrap_err().to_string();
    assert!(stale.contains("Note 3"), "{stale}");
    // Without a diff the notes go as they are.
    assert!(format_notes_for_send(&state.notes, None).unwrap().contains("3. a.txt L99 (new)"));

    let mut long = ReviewState::default();
    for n in 0..4 {
        long.add_note("a.txt", 2, Side::New, &format!("{n}{}", "x".repeat(NOTE_CAP - 1)), 0).unwrap();
    }
    assert!(format_notes_for_send(&long.notes, Some(&summary)).unwrap_err().to_string().contains("over"));
}

#[test]
fn review_task_is_read_only_unstarted_and_needs_a_model() {
    let (_tmp, project, folder) = repo();
    write(&folder, "loose.txt", "x\n");
    let summary = review_since_last(&project, Some(&folder), "main", "entomatica/1", &ReviewState::default()).unwrap();
    assert!(review_task_spec(1, "Edit a", "entomatica/1", &summary, &ReviewChoice::default()).is_err());
    let choice = ReviewChoice { model: Some("model-x".into()), ..Default::default() };
    let spec = review_task_spec(1, "Edit a", "entomatica/1", &summary, &choice).unwrap();
    assert_eq!(spec.title, "Review diff: Edit a");
    assert_eq!((spec.permission.as_str(), spec.start, spec.isolated, spec.reviews), ("plan", false, false, 1));
    assert!(spec.prompt.contains("Read-only review: do not edit files"));
    assert!(spec.prompt.contains("```diff\n"));
    assert!(spec.prompt.contains("+TWO"));
    assert!(spec.prompt.contains("Untracked files (not in the diff): loose.txt"));

    let cut = build_review_task_prompt(&ReviewPrompt {
        title: "T",
        id: 2,
        branch: "entomatica/2",
        base: None,
        diff: &"\u{e9}".repeat(50),
        untracked: &[],
        max_chars: Some(10),
    });
    assert!(cut.contains("diff truncated from 50 to 10 characters"));
    assert!(cut.contains(&format!("```diff\n{}\n```", "\u{e9}".repeat(10))));
    let empty = build_review_task_prompt(&ReviewPrompt { title: "T", id: 2, branch: "b", base: None, diff: "", untracked: &[], max_chars: None });
    assert!(empty.contains("No tracked diff content"));
}

#[test]
fn evidence_combines_changes_checks_and_pr() {
    let changes = json!({
        "id": 1, "isolated": true, "ahead": 1, "behind": 0, "total": 7, "loose": [],
        "files": [
            { "path": "a.rs", "state": "M", "added": 3, "removed": 1 },
            { "path": "b.png", "state": "A", "added": null, "removed": null },
        ],
    });
    let results = json!({ "passed": true, "rev": "5649f32", "uncommitted": false, "ran": [{ "command": "cargo test", "ok": true }] });
    let pr = json!({ "number": 12, "state": "OPEN", "url": "https://example.com/pr/12", "isDraft": false,
        "statusCheckRollup": [{ "conclusion": "SUCCESS" }, { "conclusion": "FAILURE" }, { "status": "IN_PROGRESS", "conclusion": "" }],
        "body": "dropped" });
    let mut state = ReviewState::default();
    state.mark(&"a".repeat(40), None, 5).unwrap();
    state.add_note("a.rs", 1, Side::New, "n", 0).unwrap();

    let ev = review_evidence(&changes, Some("passed"), 1, Some(&results), Some(&pr), &state);
    assert_eq!(ev["labels"], json!(["7 files edited", "1 unmerged change", "Checks: passed", "on 5649f32"]));
    assert_eq!((ev["added"].clone(), ev["removed"].clone(), ev["more"].clone()), (json!(3), json!(1), json!(5)));
    assert_eq!(ev["pr"]["number"], json!(12));
    assert_eq!(ev["pr"]["draft"], json!(false));
    assert_eq!(ev["pr"]["checks"]["success"], json!(1));
    assert_eq!(ev["pr"]["checks"]["in_progress"], json!(1));
    assert!(ev["pr"].get("body").is_none());
    assert_eq!(ev["reviewed"]["short"], json!("aaaaaaaaaa"));
    assert_eq!(ev["notes"], json!(1));
    assert_eq!(ev["note"], json!(SEPARATE));
    assert!(ev["limitations"].as_array().unwrap().contains(&json!("+5 more")));

    let bare = review_evidence(&json!({ "id": 2, "isolated": false, "loose": [] }), None, 0, None, Some(&json!({ "url": "http://x" })), &ReviewState::default());
    assert_eq!(bare["labels"], json!(["No changed files observed yet", "Checks: none configured"]));
    assert_eq!(bare["pr"], json!(null));
    assert_eq!(bare["checks"]["state"], json!("none"));
    let not_run = review_evidence(&changes, None, 2, None, None, &state);
    assert_eq!(not_run["checks"]["label"], json!("Checks: not run yet"));
    let failed = review_evidence(&changes, Some("failed"), 1, Some(&json!({ "ran": [{ "command": "npm test", "ok": false }] })), None, &state);
    assert_eq!(failed["checks"]["failed"], json!("npm test"));
}

#[test]
fn dotfiles_incremental_base_patch_cap_wording_and_quoted_paths() {
    let mut state = ReviewState::default();
    assert_eq!(state.add_note(".gitignore", 1, Side::New, "keep", 1).unwrap().file, ".gitignore");
    assert_eq!(state.add_note("./.github/workflows/ci.yml", 2, Side::New, "keep", 2).unwrap().file, ".github/workflows/ci.yml");
    assert_eq!(state.add_note("././.env", 3, Side::New, "keep", 3).unwrap().file, ".env");

    let from_oid = "1".repeat(40);
    let base_oid = "2".repeat(40);
    let head_oid = "3".repeat(40);
    let inc = ReviewDiffSummary {
        from: from_oid.clone(),
        head: head_oid,
        base: Some(base_oid.clone()),
        incremental: true,
        patch: "+".repeat(PROMPT_CAP + 100),
        ..Default::default()
    };
    let spec = review_task_spec(9, "Inc", "entomatica/9", &inc, &ReviewChoice { model: Some("m".into()), ..Default::default() }).unwrap();
    assert!(spec.prompt.contains(&format!("git diff {}..entomatica/9", &from_oid[..10])), "{}", spec.prompt);
    assert!(!spec.prompt.contains(&format!("base {}", &base_oid[..10])), "{}", spec.prompt);

    let truncated = ReviewDiffSummary { clean: true, truncated: true, ..Default::default() };
    let msg = can_mark(&truncated).unwrap_err().to_string();
    assert!(msg.contains("4 MiB") && msg.contains("bytes") && !msg.contains("characters"), "{msg}");

    let quoted_patch = concat!(
        "diff --git \"a/dir/a\\t\\\"b\\\\c.txt\" \"b/dir/a\\t\\\"b\\\\c.txt\"\n",
        "--- \"a/dir/a\\t\\\"b\\\\c.txt\"\n",
        "+++ \"b/dir/a\\t\\\"b\\\\c.txt\"\n",
        "@@ -1,1 +1,1 @@\n",
        "-old\n",
        "+new\n"
    );
    assert_eq!(diff_line(quoted_patch, "dir/a\t\"b\\c.txt", 1, Side::New), Some("+new"));
    assert_eq!(diff_line(quoted_patch, "dir/a\t\"b\\c.txt", 1, Side::Old), Some("-old"));
}
