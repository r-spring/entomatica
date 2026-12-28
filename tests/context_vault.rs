//! Integration tests for Wave 1 context-vault: Obsidian (F85), Asana (F64), and Encrypted Vault (F125).
//!
//! ZERO real network calls, ZERO real tokens, ZERO real user files. Uses a compiled tiny local
//! stand-in binary for fake `curl`, fake `secret get`, and fake `vault` helpers.

use anyhow::Result;
use entomatica::context_store::{
    append_obsidian_summary, create_obsidian_note, inject_context, obsidian_prompt_context,
    parse_frontmatter, parse_project_gid, resolve_asana_token, resolve_note_path, same_folder,
    scan_vault, truncate_chars, AsanaClient, AsanaToken, CompletionSummary, ContextLink,
    ObsidianLink, ScanOptions, TokenSource, WriteBackOutcome, CONTEXT_CHAR_CAP, REPLY_CHAR_CAP,
};
use entomatica::vault::{
    blocks_remote_push, check_before_retry, execute_upload, execute_upload_with, execute_verify,
    format_status, helper_missing, load_config, plan, question_text, redact_display,
    redact_display_args, require_trusted, run_command, sha256_hex, verify_trust_file, RunMode,
    VaultBoard, VaultOutcome, VaultQuestion, VaultRecord, VaultRunKind, VaultState, PREF_ARGS,
    PREF_COMMAND, PREF_NAME, PREF_TARGET, PREF_TIMEOUT_SECONDS, PREF_VERIFY_ARGS,
};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use tempfile::TempDir;

struct EnvGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: impl AsRef<OsStr>) -> Self {
        let prev = env::var_os(key);
        env::set_var(key, val);
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => env::set_var(self.key, v),
            None => env::remove_var(self.key),
        }
    }
}

fn windowless(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

const FAKE_TOKEN: &str = "fake-asana-pat-test-only-0123456789";

/// Compiles one tiny cross-platform stand-in executable once per test binary invocation.
/// Serves three modes selected by filename or args: fake `curl`, fake `secret`, and fake `vault`.
struct StandInBin {
    _dir: TempDir,
    curl: PathBuf,
    secret: PathBuf,
    vault_ok: PathBuf,
    vault_fail: PathBuf,
}

fn stand_in() -> &'static StandInBin {
    static BIN: OnceLock<StandInBin> = OnceLock::new();
    BIN.get_or_init(|| {
        let exe_dir = env::current_exe().expect("current_exe").parent().expect("exe parent").to_path_buf();
        let dir = tempfile::Builder::new().prefix("ento-cv-bin-").tempdir_in(exe_dir).expect("tempdir for stand-in binaries");
        let src = dir.path().join("standin.rs");
        fs::write(&src, STANDIN_SOURCE).expect("write standin.rs");

        let ext = if cfg!(windows) { ".exe" } else { "" };
        let built = dir.path().join(format!("standin{ext}"));

        let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let mut cmd = Command::new(rustc);
        windowless(&mut cmd)
            .args(["--edition=2021", "-O", "-o"])
            .arg(&built)
            .arg(&src)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd.output().expect("compile standin binary with rustc");
        assert!(
            out.status.success(),
            "standin compile failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let curl = dir.path().join(format!("fake-curl{ext}"));
        let secret = dir.path().join(format!("fake-secret{ext}"));
        let vault_ok = dir.path().join(format!("fake-vault-ok{ext}"));
        let vault_fail = dir.path().join(format!("fake-vault-fail{ext}"));
        for target in [&curl, &secret, &vault_ok, &vault_fail] {
            fs::copy(&built, target).expect("copy standin binary");
        }
        StandInBin {
            _dir: dir,
            curl,
            secret,
            vault_ok,
            vault_fail,
        }
    })
}

const STANDIN_SOURCE: &str = r##"
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        t.to_owned()
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn main() {
    let exe = env::current_exe().unwrap_or_default();
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let args: Vec<String> = env::args().skip(1).collect();

    if stem.contains("secret") {
        if args.len() == 2 && args[0] == "get" && args[1] == "ASANA_PAT" {
            println!("fake-asana-pat-test-only-0123456789");
            std::process::exit(0);
        }
        eprintln!("secret not found");
        std::process::exit(1);
    }

    if stem.contains("vault") {
        let cwd = env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let has_electron = env::vars_os().any(|(k, _)| {
            k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("ELECTRON_")
        });
        let has_vscode = env::vars_os().any(|(k, _)| {
            k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("VSCODE_")
        });
        // If an arg starts with --log=, record invocation details to that file.
        for a in &args {
            if let Some(log_path) = a.strip_prefix("--log=") {
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(Path::new(log_path))
                    .expect("open vault log");
                let _ = writeln!(
                    f,
                    "{{\"cwd\":\"{}\",\"args\":\"{}\",\"has_electron\":{},\"has_vscode\":{}}}",
                    json_escape(&cwd),
                    json_escape(&args.join(" ")),
                    has_electron,
                    has_vscode
                );
            }
        }
        if args.iter().any(|a| a == "--verify-ok") {
            std::process::exit(0);
        }
        if args.iter().any(|a| a == "--verify-miss") {
            std::process::exit(2);
        }
        if stem.contains("fail") {
            std::process::exit(3);
        }
        std::process::exit(0);
    }

    if stem.contains("curl") {
        let mut stdin_buf = String::new();
        let _ = io::stdin().read_to_string(&mut stdin_buf);
        let mut url = String::new();
        let mut method = String::from("GET");
        let mut auth_header = String::new();
        let mut body = String::new();
        for line in stdin_buf.lines() {
            if let Some(v) = line.strip_prefix("url = ") {
                url = unquote(v);
            } else if let Some(v) = line.strip_prefix("request = ") {
                method = unquote(v);
            } else if let Some(v) = line.strip_prefix("header = ") {
                let h = unquote(v);
                if h.starts_with("Authorization:") {
                    auth_header = h;
                }
            } else if let Some(v) = line.strip_prefix("data-raw = ") {
                body = unquote(v);
            }
        }

        let expected_token = "fake-asana-pat-test-only-0123456789";
        let argv_joined = args.join(" ");
        let token_in_argv = argv_joined.contains(expected_token);
        let auth_ok = auth_header == format!("Authorization: Bearer {expected_token}");

        if let Ok(log_path) = env::var("ENTOMATICA_FAKE_CURL_LOG") {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
                let _ = writeln!(
                    f,
                    "{{\"method\":\"{}\",\"url\":\"{}\",\"token_in_argv\":{},\"auth_ok\":{},\"argv\":\"{}\",\"body\":\"{}\"}}",
                    json_escape(&method),
                    json_escape(&url),
                    token_in_argv,
                    auth_ok,
                    json_escape(&argv_joined),
                    json_escape(&body)
                );
            }
        }

        if !auth_ok {
            println!("{{\"errors\":[{{\"message\":\"Not Authorized\"}}]}}\n401");
            std::process::exit(0);
        }

        let (resp_json, status): (String, u16) = if url.contains("/workspaces") {
            (
                r#"{"data":[{"gid":"ws1","name":"Example Workspace"}]}"#.to_owned(),
                200,
            )
        } else if url.contains("/projects?workspace=ws1") {
            (
                r#"{"data":[{"gid":"proj2","name":"Zeta"},{"gid":"proj1","name":"Alpha"}]}"#.to_owned(),
                200,
            )
        } else if url.contains("/projects/proj1/tasks") && !url.contains("offset=page2") {
            (
                r#"{"data":[{"gid":"t1","name":"First task","permalink_url":"https://app.asana.com/0/proj1/t1"},{"gid":"t_blank","name":"   "}],"next_page":{"offset":"page2"}}"#.to_owned(),
                200,
            )
        } else if url.contains("/projects/proj1/tasks") && url.contains("offset=page2") {
            (
                r#"{"data":[{"gid":"t2","name":"Second task","permalink_url":"https://app.asana.com/0/proj1/t2"}]}"#.to_owned(),
                200,
            )
        } else if url.contains("/projects/proj1?") {
            (r#"{"data":{"gid":"proj1","name":"Alpha"}}"#.to_owned(), 200)
        } else if url.contains("/tasks/t_redir") {
            (r#"{}"#.to_owned(), 302)
        } else if url.contains("/tasks/t_missing") {
            (
                r#"{"errors":[{"message":"task: Unknown object: t_missing"}]}"#.to_owned(),
                404,
            )
        } else if url.contains("/tasks/t1/stories") && method == "GET" {
            let mut entries = Vec::new();
            entries.push(r#"{"type":"system","text":"created task","created_at":"2026-12-01T00:00:00Z","created_by":{"name":"System"}}"#.to_owned());
            for i in 1..=12 {
                let text = if i == 12 {
                    "🚀".repeat(850)
                } else {
                    format!("Comment number {i}")
                };
                entries.push(format!(
                    "{{\"type\":\"comment\",\"text\":\"{}\",\"created_at\":\"2026-12-{:02}T10:00:00Z\",\"created_by\":{{\"name\":\"Alex\"}}}}",
                    json_escape(&text),
                    i
                ));
            }
            (format!("{{\"data\":[{}]}}", entries.join(",")), 200)
        } else if url.contains("/tasks/t1/stories") && method == "POST" {
            (r#"{"data":{"gid":"story99"}}"#.to_owned(), 201)
        } else if url.contains("/tasks/t1?") && method == "GET" {
            let long_notes = "é".repeat(6200);
            (
                format!(
                    "{{\"data\":{{\"gid\":\"t1\",\"name\":\"Ship vault\",\"notes\":\"{}\",\"permalink_url\":\"https://app.asana.com/0/proj1/t1\",\"completed\":false,\"due_on\":\"2026-12-31\",\"assignee\":{{\"name\":\"Sam\"}}}}}}",
                    json_escape(&long_notes)
                ),
                200,
            )
        } else if url.contains("/tasks?opt_fields=name,permalink_url") && method == "POST" {
            (
                r#"{"data":{"gid":"t_new","name":"Created Task","permalink_url":"https://app.asana.com/0/proj1/t_new"}}"#.to_owned(),
                201,
            )
        } else {
            (
                format!("{{\"errors\":[{{\"message\":\"Unhandled URL: {}\"}}]}}", json_escape(&url)),
                404,
            )
        };

        print!("{resp_json}\n{status}");
        let _ = io::stdout().flush();
        std::process::exit(0);
    }

    let _ = fs::metadata(&exe);
    std::process::exit(99);
}
"##;

/// In-memory `VaultBoard` test harness backed by a real project directory and optional trust file.
struct TestBoard {
    project: PathBuf,
    prefs: HashMap<String, String>,
    entomatica_home: PathBuf,
}

impl TestBoard {
    fn new(project: PathBuf, entomatica_home: PathBuf) -> Self {
        Self {
            project,
            prefs: HashMap::new(),
            entomatica_home,
        }
    }

    fn set_pref(&mut self, key: &str, value: &str) {
        self.prefs.insert(key.to_owned(), value.to_owned());
    }

    fn trust_now(&mut self, board_id: &str) {
        self.set_pref("board", board_id);
        let boards_dir = self.entomatica_home.join("boards");
        fs::create_dir_all(&boards_dir).unwrap();
        fs::write(
            boards_dir.join(board_id),
            self.project.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }
}

impl VaultBoard for TestBoard {
    fn project(&self) -> &Path {
        &self.project
    }

    fn pref(&self, key: &str) -> Result<Option<String>> {
        Ok(self.prefs.get(key).cloned())
    }

    fn is_trusted(&self) -> Result<bool> {
        verify_trust_file(
            &self.entomatica_home,
            &self.project,
            self.prefs.get("board").map(String::as_str),
        )
    }
}

// =================================================================================================
// F85: Obsidian Context Store Tests
// =================================================================================================

#[test]
fn obsidian_vault_scan_skips_hidden_and_warns_on_caps() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("vault");
    fs::create_dir_all(root.join(".obsidian")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join(".trash")).unwrap();
    fs::create_dir_all(root.join(".hidden")).unwrap();
    fs::create_dir_all(root.join("projects/deep/nested")).unwrap();

    fs::write(root.join(".obsidian/workspace.md"), "# skip").unwrap();
    fs::write(root.join(".git/info.md"), "# skip").unwrap();
    fs::write(root.join(".trash/old.md"), "# skip").unwrap();
    fs::write(root.join(".hidden/secret.md"), "# skip").unwrap();
    fs::write(root.join("ignore.txt"), "not markdown").unwrap();

    fs::write(
        root.join("root-note.md"),
        "---\ntitle: Root Title\ntags: [alpha, beta]\n---\nHello world\n",
    )
    .unwrap();
    fs::write(root.join("projects/a.md"), "# A").unwrap();
    fs::write(root.join("projects/deep/nested/leaf.md"), "# Leaf").unwrap();
    fs::write(root.join("projects/huge.md"), "x".repeat(4096)).unwrap();

    // Standard scan with frontmatter indexing and a tight file-size cap (1 KiB).
    let scan = scan_vault(
        &root,
        &ScanOptions {
            max_file_bytes: 1024,
            read_frontmatter: true,
            ..ScanOptions::default()
        },
    )
    .unwrap();

    let paths: Vec<&str> = scan.notes.iter().map(|n| n.rel_path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["projects/a.md", "projects/deep/nested/leaf.md", "root-note.md"]
    );
    assert!(!scan.truncated);
    assert_eq!(scan.skipped_oversized, 1);
    assert!(
        scan.warning
            .as_deref()
            .is_some_and(|w| w.contains("skipped 1 note larger than")),
        "expected loud warning on oversized note: {:?}",
        scan.warning
    );
    let root_entry = scan
        .notes
        .iter()
        .find(|n| n.rel_path == "root-note.md")
        .unwrap();
    assert_eq!(root_entry.title.as_deref(), Some("Root Title"));
    assert_eq!(root_entry.tags, vec!["alpha", "beta"]);

    // Note count cap triggers truncated + warning.
    let capped = scan_vault(
        &root,
        &ScanOptions {
            max_notes: 2,
            ..ScanOptions::default()
        },
    )
    .unwrap();
    assert!(capped.truncated);
    assert_eq!(capped.notes.len(), 2);
    assert!(capped
        .warning
        .as_deref()
        .is_some_and(|w| w.contains("2 note limit")));

    // Depth cap triggers truncated + warning.
    let shallow = scan_vault(
        &root,
        &ScanOptions {
            max_depth: 1,
            ..ScanOptions::default()
        },
    )
    .unwrap();
    assert!(shallow.truncated);
    assert!(shallow
        .warning
        .as_deref()
        .is_some_and(|w| w.contains("deeper than 1 levels")));
    assert!(!shallow
        .notes
        .iter()
        .any(|n| n.rel_path.contains("nested")));
}

#[test]
fn obsidian_frontmatter_zero_copy_parser() {
    let doc = "\u{feff}---\r\ntitle: \"Phase 1: Init\"\r\nstatus: active # trailing comment\r\ntags:\r\n  - rust\r\n  - 'context store'\r\naliases: [cv, \"vault spec\"]\r\n---\r\n# Heading\r\nBody text.\r\n";
    let fm = parse_frontmatter(doc);
    assert!(fm.raw.is_some());
    assert_eq!(fm.title(), Some("Phase 1: Init"));
    assert_eq!(fm.get("STATUS"), Some("active"));
    assert_eq!(fm.tags(), vec!["rust", "context store"]);
    assert_eq!(fm.list("aliases"), Some(&["cv", "vault spec"][..]));
    assert_eq!(fm.body, "# Heading\r\nBody text.\r\n");

    // Verify true zero-copy borrowing (returned slices point inside `doc`).
    let base = doc.as_ptr() as usize;
    let end = base + doc.len();
    let title_ptr = fm.title().unwrap().as_ptr() as usize;
    let body_ptr = fm.body.as_ptr() as usize;
    assert!(title_ptr >= base && title_ptr < end);
    assert!(body_ptr >= base && body_ptr <= end);

    // Unclosed frontmatter falls back cleanly to plain body.
    let unclosed = "---\ntitle: Missing Close\nJust text";
    let fm2 = parse_frontmatter(unclosed);
    assert!(fm2.raw.is_none());
    assert_eq!(fm2.body, unclosed);

    // Horizontal rule later in document is not treated as frontmatter.
    let hr = "# Note\n---\nSection 2";
    let fm3 = parse_frontmatter(hr);
    assert!(fm3.raw.is_none());
    assert_eq!(fm3.body, hr);
}

#[test]
fn obsidian_path_traversal_guard_and_utf8_prompt_injection() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    let outside = tmp.path().join("outside.md");
    fs::create_dir_all(&vault_dir).unwrap();
    fs::write(&outside, "# Secret outside vault").unwrap();

    // Path traversal, absolute note, non-md extension, and missing note must all fail.
    for bad in ["../outside.md", "sub/../../outside.md", "plain.txt", "missing.md"] {
        let link = ObsidianLink {
            folder: vault_dir.clone(),
            note: bad.to_owned(),
        };
        assert!(
            resolve_note_path(&link).is_err(),
            "expected rejection for {bad}"
        );
    }
    let abs_link = ObsidianLink {
        folder: vault_dir.clone(),
        note: outside.to_string_lossy().into_owned(),
    };
    assert!(resolve_note_path(&abs_link).is_err());

    // Symlink escape guard (where OS permits creating symlinks in temp dir).
    let link_path = vault_dir.join("escape.md");
    #[cfg(unix)]
    let symlink_created = std::os::unix::fs::symlink(&outside, &link_path).is_ok();
    #[cfg(windows)]
    let symlink_created = std::os::windows::fs::symlink_file(&outside, &link_path).is_ok();
    if symlink_created {
        let sym_link = ObsidianLink {
            folder: vault_dir.clone(),
            note: "escape.md".to_owned(),
        };
        let err = resolve_note_path(&sym_link).unwrap_err();
        assert!(
            err.to_string().contains("symbolic link"),
            "unexpected symlink error: {err:#}"
        );
    }

    // UTF-8 boundary-safe truncation at 6,000 chars.
    let unicode_body = format!("{}{}", "日本語".repeat(1500), "🚀".repeat(2000)); // 6,500 Unicode chars
    let (prefix, cut) = truncate_chars(&unicode_body, CONTEXT_CHAR_CAP);
    assert!(cut);
    assert_eq!(prefix.chars().count(), CONTEXT_CHAR_CAP);

    let note_file = vault_dir.join("spec.md");
    fs::write(
        &note_file,
        format!("---\ntitle: Spec Doc\ntags: [f85, utf8]\n---\n{unicode_body}"),
    )
    .unwrap();
    let link = ObsidianLink {
        folder: vault_dir.clone(),
        note: "spec.md".to_owned(),
    };
    let ctx = obsidian_prompt_context(&link, Some("2026-12-21T00:00:00Z")).unwrap();
    assert!(ctx.truncated);
    assert_eq!(ctx.chars_included, CONTEXT_CHAR_CAP);
    assert_eq!(ctx.frontmatter_title.as_deref(), Some("Spec Doc"));
    assert_eq!(ctx.frontmatter_tags, vec!["f85", "utf8"]);
    assert!(ctx.block.contains("Title: Spec Doc"));
    assert!(ctx.block.contains("Tags: f85, utf8"));
    assert!(ctx.block.contains("cut at 6,000 characters"));

    let combined = inject_context("Implement feature X.", &ctx.block);
    assert!(combined.starts_with("Implement feature X.\n\nObsidian context"));
    assert!(same_folder(&vault_dir, &vault_dir.join(".")));
}

#[test]
fn obsidian_create_and_append_respects_opt_in_and_never_recreates_missing() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    fs::create_dir_all(&vault_dir).unwrap();

    // Unique note creation + collision avoidance + Windows reserved name guard.
    let first = create_obsidian_note(&vault_dir, "Sprint Plan", "Initial body").unwrap();
    let second = create_obsidian_note(&vault_dir, "Sprint Plan", "Second body").unwrap();
    let reserved = create_obsidian_note(&vault_dir, "CON", "Reserved").unwrap();
    assert_eq!(first.note, "Sprint Plan.md");
    assert_eq!(second.note, "Sprint Plan (2).md");
    assert_eq!(reserved.note, "_CON.md");

    let summary = CompletionSummary {
        task_id: 42,
        title: "Wire vault finish".to_owned(),
        branch: Some("entomatica/42".to_owned()),
        target_branch: Some("main".to_owned()),
        last_reply: Some("é".repeat(REPLY_CHAR_CAP + 150)),
        timestamp_utc: "2026-12-21T05:00:00Z".to_owned(),
    };

    // Opt-in = false MUST NOT touch the note.
    let before = fs::read_to_string(vault_dir.join(&first.note)).unwrap();
    let skipped = append_obsidian_summary(&first, &summary, false).unwrap();
    assert_eq!(skipped, WriteBackOutcome::SkippedNotOptedIn);
    assert_eq!(fs::read_to_string(vault_dir.join(&first.note)).unwrap(), before);

    // Opt-in = true appends concise section with reply capped at 3,000 chars.
    let written = append_obsidian_summary(&first, &summary, true).unwrap();
    assert_eq!(written, WriteBackOutcome::Written);
    let after = fs::read_to_string(vault_dir.join(&first.note)).unwrap();
    assert!(after.starts_with(&before));
    assert!(after.contains("## Entomatica result — 2026-12-21T05:00:00Z"));
    assert!(after.contains("entomatica/42 was merged into main"));
    assert!(after.contains("cut at 3,000 characters"));

    // Deleting the note and appending MUST error and MUST NOT recreate it.
    let note_path = vault_dir.join(&first.note);
    fs::remove_file(&note_path).unwrap();
    assert!(append_obsidian_summary(&first, &summary, true).is_err());
    assert!(!note_path.exists());
}

// =================================================================================================
// F64: Asana Context Store Tests
// =================================================================================================

#[test]
fn asana_token_security_and_credential_command() {
    let bin = stand_in();

    // Token rejects control characters (prevents HTTP header / curl config injection).
    assert!(AsanaToken::new("").is_err());
    assert!(AsanaToken::new("abc\ndef").is_err());
    assert!(AsanaToken::new("abc\rdef").is_err());
    assert!(AsanaToken::new("abc\0def").is_err());
    assert!(AsanaToken::new("abc\tdef").is_err());
    assert!(AsanaToken::new("abc\x1bdef").is_err());
    assert!(AsanaToken::new("abc\x7fdef").is_err());

    // Resolve via fake `secret get ASANA_PAT` credential command (not env).
    let token = resolve_asana_token(&[
        TokenSource::Env("ENTOMATICA_NONEXISTENT_ASANA_VAR_TEST".to_owned()),
        TokenSource::Command {
            program: bin.secret.clone(),
            args: vec!["get".to_owned(), "ASANA_PAT".to_owned()],
        },
    ])
    .unwrap();

    // Debug and Display must never leak the token.
    assert!(!format!("{token:?}").contains(FAKE_TOKEN));
    assert!(!format!("{token}").contains(FAKE_TOKEN));
    assert_eq!(format!("{token}"), "[REDACTED]");

    // ContextLink::Asana must never accept or store a token field.
    let link = ContextLink::Asana {
        task_gid: "t1".to_owned(),
        project_gid: Some("proj1".to_owned()),
        name: Some("Ship vault".to_owned()),
        url: Some("https://app.asana.com/0/proj1/t1".to_owned()),
        write_back: true,
    };
    let serialized = serde_json::to_string(&link).unwrap();
    assert!(!serialized.contains("token"));
    let poisoned = r#"{"kind":"asana","task_gid":"t1","token":"secret"}"#;
    assert!(serde_json::from_str::<ContextLink>(poisoned).is_err());

    // Project GID parsing.
    assert_eq!(parse_project_gid("1234567890").as_deref(), Some("1234567890"));
    assert_eq!(
        parse_project_gid("https://app.asana.com/1/999/project/445566/list/1").as_deref(),
        Some("445566")
    );
    assert_eq!(
        parse_project_gid("https://app.asana.com/0/778899/board").as_deref(),
        Some("778899")
    );
    assert_eq!(parse_project_gid("not-a-gid"), None);
}

#[test]
fn asana_client_via_fake_curl_stdin_no_argv_token_leak() {
    let bin = stand_in();
    let tmp = TempDir::new().unwrap();
    let log_file = tmp.path().join("curl.jsonl");
    let _curl_log_guard = EnvGuard::set("ENTOMATICA_FAKE_CURL_LOG", &log_file);

    let token = AsanaToken::new(FAKE_TOKEN).unwrap();
    let client = AsanaClient::with_curl(token, bin.curl.clone()).unwrap();

    // Workspaces & sorted projects.
    let workspaces = client.workspaces().unwrap();
    assert_eq!(workspaces.items.len(), 1);
    assert_eq!(workspaces.items[0].gid, "ws1");

    let projects = client.projects("ws1").unwrap();
    assert_eq!(projects.items.len(), 2);
    assert_eq!(projects.items[0].name, "Alpha");
    assert_eq!(projects.items[1].name, "Zeta");
    assert_eq!(client.project_name("proj1").unwrap(), "Alpha");

    // Paginated open tasks (2 pages, filters blank name).
    let tasks = client.open_tasks("proj1").unwrap();
    assert!(!tasks.truncated);
    assert_eq!(tasks.items.len(), 2);
    assert_eq!(tasks.items[0].gid, "t1");
    assert_eq!(tasks.items[1].gid, "t2");

    // Task context: description capped at 6,000 UTF-8 chars, 10 of 12 comments, 800-char comment cap.
    let ctx = client
        .task_context("t1", Some("2026-12-21T05:10:00Z"))
        .unwrap();
    assert!(ctx.description_truncated);
    assert_eq!(ctx.comments_included, 10);
    assert_eq!(ctx.comments_omitted, 2);
    assert!(ctx.block.contains("Task: Ship vault"));
    assert!(ctx.block.contains("Due: 2026-12-31"));
    assert!(ctx.block.contains("Assignee: Sam"));
    assert!(ctx.block.contains("cut at 6,000 characters"));
    assert!(ctx.block.contains("(2 older not shown)"));
    assert!(ctx.block.contains("cut at 800 characters"));

    // Create task.
    let created = client.create_task("proj1", "Created Task", "Body").unwrap();
    assert_eq!(created.gid, "t_new");

    // Completion note: opted-out makes ZERO additional curl calls.
    let summary = CompletionSummary {
        task_id: 7,
        title: "Ship vault".to_owned(),
        branch: Some("entomatica/7".to_owned()),
        target_branch: Some("main".to_owned()),
        last_reply: Some("All done cleanly.".to_owned()),
        timestamp_utc: "2026-12-21T05:15:00Z".to_owned(),
    };
    let count_before_skip = fs::read_to_string(&log_file).unwrap().lines().count();
    assert_eq!(
        client.post_completion_note("t1", &summary, false).unwrap(),
        WriteBackOutcome::SkippedNotOptedIn
    );
    assert_eq!(
        fs::read_to_string(&log_file).unwrap().lines().count(),
        count_before_skip
    );

    // Completion note: opted-in posts story via POST.
    assert_eq!(
        client.post_completion_note("t1", &summary, true).unwrap(),
        WriteBackOutcome::Written
    );

    // Error & redirect refusal handling.
    let err_404 = client.task_context("t_missing", None).unwrap_err();
    assert!(err_404.to_string().contains("Asana answered 404"));
    assert!(err_404.to_string().contains("Unknown object"));

    let err_redir = client.task_context("t_redir", None).unwrap_err();
    assert!(err_redir.to_string().contains("redirect 302"));

    // Inspect every logged curl invocation: token MUST NEVER appear in argv and MUST pass via stdin.
    let log_text = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<Value> = log_text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.len() >= 8);
    for entry in &lines {
        assert_eq!(
            entry["token_in_argv"].as_bool(),
            Some(false),
            "token leaked to curl argv: {entry}"
        );
        assert_eq!(
            entry["auth_ok"].as_bool(),
            Some(true),
            "Authorization header missing from stdin config: {entry}"
        );
        let argv = entry["argv"].as_str().unwrap_or("");
        assert_eq!(
            argv.split(' ').next(),
            Some("-q"),
            "curl must pass -q (--disable) first: {argv}"
        );
        assert!(argv.contains("--config -"));
        assert!(argv.contains("--max-redirs 0"));
        assert!(argv.contains("--proto =https"));
    }

    let post_story = lines
        .iter()
        .find(|e| e["method"] == "POST" && e["url"].as_str().unwrap_or("").contains("/stories"))
        .expect("POST /stories logged");
    assert!(post_story["body"]
        .as_str()
        .unwrap_or("")
        .contains("Entomatica finished"));
}

// =================================================================================================
// F125: Encrypted Vault Without Remote Tests
// =================================================================================================

#[test]
fn vault_strictly_enforces_board_trust_and_rejects_in_repo_command() {
    let bin = stand_in();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let log_file = tmp.path().join("untrusted-vault.log");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();

    // 1. Command inside the repository MUST be rejected even lexically or via symlink.
    let in_repo_cmd = repo.join("tools").join("evil.exe");
    fs::create_dir_all(in_repo_cmd.parent().unwrap()).unwrap();
    fs::write(&in_repo_cmd, "not allowed").unwrap();
    let mut bad_board = TestBoard::new(repo.clone(), home.clone());
    bad_board.set_pref(PREF_COMMAND, &in_repo_cmd.to_string_lossy());
    bad_board.set_pref(PREF_TARGET, "local-vault");
    let err = load_config(&bad_board).unwrap_err();
    assert!(
        err.to_string().contains("inside the repository"),
        "expected inside-repo rejection: {err:#}"
    );

    // 2. External command on an UNTRUSTED board MUST NEVER execute.
    let mut untrusted = TestBoard::new(repo.clone(), home.clone());
    untrusted.set_pref("board", "0123456789abcdef0123456789abcdef");
    untrusted.set_pref(PREF_COMMAND, &bin.vault_ok.to_string_lossy());
    untrusted.set_pref(PREF_TARGET, "encrypted-vault");
    untrusted.set_pref(
        PREF_ARGS,
        &serde_json::to_string(&vec![
            "upload".to_owned(),
            format!("--log={}", log_file.display()),
        ])
        .unwrap(),
    );
    untrusted.set_pref(
        PREF_VERIFY_ARGS,
        &serde_json::to_string(&vec!["--verify-ok"]).unwrap(),
    );

    assert!(blocks_remote_push(&untrusted).unwrap());
    let finish_plan = plan(&untrusted).unwrap().unwrap();
    assert!(!finish_plan.trusted);
    assert!(finish_plan.summary.contains("entomatica trust"));

    assert!(require_trusted(&untrusted).is_err());
    assert!(run_command(
        &untrusted,
        &finish_plan.destination,
        VaultRunKind::Upload,
        RunMode::Captured
    )
    .is_err());

    let mut rec = VaultRecord::pending(
        &finish_plan.destination,
        "main",
        "1234567890abcdef",
        "2026-12-21T05:00:00Z",
    );
    assert!(execute_upload(
        &untrusted,
        &finish_plan.destination,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:01:00Z"
    )
    .is_err());
    assert_eq!(rec.state, VaultState::Pending);
    assert_eq!(rec.attempts, 0);
    assert_eq!(rec.last.as_ref().unwrap().outcome, VaultOutcome::Untrusted);
    assert!(execute_verify(
        &untrusted,
        &finish_plan.destination,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:01:00Z"
    )
    .is_err());

    // Prove the untrusted vault helper was NEVER spawned.
    assert!(
        !log_file.exists(),
        "untrusted board's vault helper must never execute"
    );
}

#[test]
fn vault_trusted_upload_refusal_retry_verify_and_env_scrub() {
    let bin = stand_in();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let log_file = tmp.path().join("trusted-vault.log");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();

    // FIPS 180-4 SHA-256 check vector.
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // Plant ELECTRON_ and VSCODE_ vars in process env to verify scrubbing before spawning helper.
    let _electron_guard = EnvGuard::set("ELECTRON_TEST_SCRUB", "1");
    let _vscode_guard = EnvGuard::set("VSCODE_TEST_SCRUB", "1");

    let mut board = TestBoard::new(repo.clone(), home.clone());
    board.trust_now("abcdef0123456789abcdef0123456789");
    board.set_pref(PREF_COMMAND, &bin.vault_fail.to_string_lossy());
    board.set_pref(PREF_TARGET, "primary-vault");
    board.set_pref(PREF_NAME, "Primary Vault");
    board.set_pref(PREF_TIMEOUT_SECONDS, "30");
    board.set_pref(
        PREF_ARGS,
        &serde_json::to_string(&vec![
            "push".to_owned(),
            "--target".to_owned(),
            "primary-vault".to_owned(),
            format!("--log={}", log_file.display()),
        ])
        .unwrap(),
    );
    board.set_pref(
        PREF_VERIFY_ARGS,
        &serde_json::to_string(&vec![
            "--verify-ok".to_owned(),
            format!("--log={}", log_file.display()),
        ])
        .unwrap(),
    );

    let dest_fail = load_config(&board).unwrap().unwrap();
    assert_eq!(dest_fail.name, "Primary Vault");
    assert_eq!(dest_fail.target, "primary-vault");
    assert!(helper_missing(&dest_fail).is_none());

    // First upload attempt: helper exits 3 (refused). Local merge remains recorded; upload stays pending.
    let mut rec = VaultRecord::pending(
        &dest_fail,
        "main",
        "46c26d5abcdef1234",
        "2026-12-21T05:00:00Z",
    );
    let outcome = execute_upload(
        &board,
        &dest_fail,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:01:00Z",
    )
    .unwrap();
    assert_eq!(outcome, VaultOutcome::Refused);
    assert_eq!(rec.state, VaultState::Pending);
    assert!(!rec.uncertain);
    assert_eq!(rec.attempts, 1);
    let status_pending = format_status(&rec);
    assert!(status_pending.contains("Merged into main (46c26d5) locally"));
    assert!(status_pending.contains("its helper refused it (exit 3)"));

    // Verify helper ran with repo cwd, exact args, and scrubbed ELECTRON_/VSCODE_ env.
    let log_line: Value = serde_json::from_str(
        fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(log_line["has_electron"].as_bool(), Some(false));
    assert_eq!(log_line["has_vscode"].as_bool(), Some(false));
    assert!(log_line["args"]
        .as_str()
        .unwrap_or("")
        .contains("push --target primary-vault"));

    // Verify helper settling an uncertain pending record via verify_args (exit 0).
    rec.uncertain = true;
    let q_uncertain = check_before_retry(&rec, &dest_fail, "46c26d5abcdef1234", true);
    assert!(matches!(
        q_uncertain,
        Some(VaultQuestion::UncertainLastRun { .. })
    ));
    let (q_title, _, q_yes) = question_text(q_uncertain.as_ref().unwrap());
    assert!(q_title.contains("Primary Vault"));
    assert_eq!(q_yes, "Upload again");

    let verified = execute_verify(
        &board,
        &dest_fail,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:02:00Z",
    )
    .unwrap();
    assert!(verified);
    assert_eq!(rec.state, VaultState::Uploaded);
    assert!(!rec.uncertain);
    assert!(format_status(&rec).contains("already had it (its helper checked)"));

    // Switch to succeeding helper (destination ID changes -> check_before_retry flags it!).
    board.set_pref(PREF_COMMAND, &bin.vault_ok.to_string_lossy());
    let dest_ok = load_config(&board).unwrap().unwrap();
    assert_ne!(dest_ok.id, dest_fail.id);
    assert!(matches!(
        check_before_retry(&rec, &dest_ok, "46c26d5abcdef1234", true),
        Some(VaultQuestion::DestinationChanged { .. })
    ));

    // Re-approve for dest_ok and upload cleanly.
    let mut rec2 = VaultRecord::pending(
        &dest_ok,
        "main",
        "99aabbccddeeff00",
        "2026-12-21T05:03:00Z",
    );
    let ok_outcome = execute_upload(
        &board,
        &dest_ok,
        &mut rec2,
        RunMode::Captured,
        "2026-12-21T05:04:00Z",
    )
    .unwrap();
    assert_eq!(ok_outcome, VaultOutcome::Uploaded);
    assert_eq!(rec2.state, VaultState::Uploaded);
    assert_eq!(
        format_status(&rec2),
        "Merged into main (99aabbc) and uploaded to Primary Vault."
    );

    // Branch moved question check.
    assert!(matches!(
        check_before_retry(&rec2, &dest_ok, "deadbeef12345678", false),
        Some(VaultQuestion::BranchMoved {
            contains_merged: false,
            ..
        })
    ));

    // Missing helper check does not spawn and reports clear reason.
    let mut missing_board = TestBoard::new(repo.clone(), home.clone());
    missing_board.trust_now("abcdef0123456789abcdef0123456789");
    let ghost = tmp.path().join(if cfg!(windows) {
        "does-not-exist.exe"
    } else {
        "does-not-exist"
    });
    missing_board.set_pref(PREF_COMMAND, &ghost.to_string_lossy());
    missing_board.set_pref(PREF_TARGET, "ghost-vault");
    let dest_ghost = load_config(&missing_board).unwrap().unwrap();
    assert!(helper_missing(&dest_ghost)
        .as_deref()
        .is_some_and(|w| w.contains("is not installed")));
    let mut rec_ghost = VaultRecord::pending(
        &dest_ghost,
        "main",
        "11223344",
        "2026-12-21T05:05:00Z",
    );
    assert_eq!(
        execute_upload(
            &missing_board,
            &dest_ghost,
            &mut rec_ghost,
            RunMode::Captured,
            "2026-12-21T05:05:01Z"
        )
        .unwrap(),
        VaultOutcome::MissingHelper
    );
}

#[test]
fn vault_execute_upload_with_persists_uploading_before_spawn() {
    let bin = stand_in();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let log_file = tmp.path().join("hook-vault.log");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();

    let mut board = TestBoard::new(repo, home);
    board.trust_now("abcdef0123456789abcdef0123456789");
    board.set_pref(PREF_COMMAND, &bin.vault_ok.to_string_lossy());
    board.set_pref(PREF_TARGET, "hook-vault");
    board.set_pref(
        PREF_ARGS,
        &serde_json::to_string(&vec![format!("--log={}", log_file.display())]).unwrap(),
    );
    let dest = load_config(&board).unwrap().unwrap();
    let mut rec = VaultRecord::pending(&dest, "main", "1122334455667788", "2026-12-21T05:00:00Z");

    let mut saw_uploading = false;
    let outcome = execute_upload_with(
        &board,
        &dest,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:01:00Z",
        |in_flight| {
            assert_eq!(in_flight.state, VaultState::Uploading);
            assert!(in_flight.uncertain);
            assert_eq!(in_flight.attempts, 1);
            assert!(!log_file.exists(), "before_spawn must run before spawning helper");
            saw_uploading = true;
            Ok(())
        },
    )
    .unwrap();
    assert!(saw_uploading);
    assert_eq!(outcome, VaultOutcome::Uploaded);
    assert_eq!(rec.state, VaultState::Uploaded);
    assert!(!rec.uncertain);

    // If before_spawn fails, the helper must never be spawned.
    let log_blocked = tmp.path().join("blocked-vault.log");
    board.set_pref(
        PREF_ARGS,
        &serde_json::to_string(&vec![format!("--log={}", log_blocked.display())]).unwrap(),
    );
    let dest_blocked = load_config(&board).unwrap().unwrap();
    let mut rec_blocked =
        VaultRecord::pending(&dest_blocked, "main", "1122334455667788", "2026-12-21T05:02:00Z");
    let err = execute_upload_with(
        &board,
        &dest_blocked,
        &mut rec_blocked,
        RunMode::Captured,
        "2026-12-21T05:02:01Z",
        |_| anyhow::bail!("simulated persistence failure"),
    )
    .unwrap_err();
    assert!(err.to_string().contains("simulated persistence failure"));
    assert!(!log_blocked.exists());
}

#[test]
fn vault_execute_verify_rejects_destination_mismatch() {
    let bin = stand_in();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let log_file = tmp.path().join("verify-mismatch.log");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();

    let mut board = TestBoard::new(repo, home);
    board.trust_now("abcdef0123456789abcdef0123456789");
    board.set_pref(PREF_COMMAND, &bin.vault_ok.to_string_lossy());
    board.set_pref(PREF_TARGET, "vault-a");
    board.set_pref(
        PREF_VERIFY_ARGS,
        &serde_json::to_string(&vec![
            "--verify-ok".to_owned(),
            format!("--log={}", log_file.display()),
        ])
        .unwrap(),
    );
    let dest_a = load_config(&board).unwrap().unwrap();
    let mut rec = VaultRecord::pending(&dest_a, "main", "aabbccdd", "2026-12-21T05:00:00Z");
    rec.uncertain = true;

    board.set_pref(PREF_TARGET, "vault-b");
    let dest_b = load_config(&board).unwrap().unwrap();
    assert_ne!(dest_a.id, dest_b.id);

    let err = execute_verify(
        &board,
        &dest_b,
        &mut rec,
        RunMode::Captured,
        "2026-12-21T05:01:00Z",
    )
    .unwrap_err();
    assert!(err.to_string().contains("destination changed"));
    assert_eq!(rec.state, VaultState::Pending);
    assert!(rec.uncertain);
    assert!(!log_file.exists());
}

#[test]
fn vault_redact_display_handles_spaced_flags_bearer_and_userinfo() {
    let args = vec![
        "--token=my secret value".to_owned(),
        "--password".to_owned(),
        "hunter 2".to_owned(),
        "--secret".to_owned(),
        "top-secret".to_owned(),
        "--header".to_owned(),
        "Authorization: Bearer tok-abc-123".to_owned(),
        "Bearer".to_owned(),
        "tok-split-456".to_owned(),
        "https://alice:s3cr3t@vault.example.com/repo".to_owned(),
    ];
    let redacted = redact_display_args(&args);
    let joined = redacted.join(" ");
    for leaked in [
        "my secret value",
        "hunter 2",
        "top-secret",
        "tok-abc-123",
        "tok-split-456",
        "s3cr3t",
    ] {
        assert!(
            !joined.contains(leaked),
            "secret {leaked:?} leaked in {joined:?}"
        );
    }
    assert!(joined.contains("--token=[REDACTED]"));
    assert!(joined.contains("--password [REDACTED]"));
    assert!(joined.contains("--secret [REDACTED]"));
    assert!(joined.contains("Bearer [REDACTED]"));
    assert!(joined.contains("https://alice:[REDACTED]@vault.example.com/repo"));

    let line = redact_display("helper --token abc https://bob:pw@host/x");
    assert!(!line.contains("abc"));
    assert!(!line.contains(":pw@"));
}

#[test]
fn vault_rejects_symlink_pointing_into_repo() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let in_repo = repo.join(if cfg!(windows) {
        "evil.exe"
    } else {
        "evil.sh"
    });
    fs::write(&in_repo, "payload").unwrap();

    let symlink_path = outside.join(if cfg!(windows) {
        "link.exe"
    } else {
        "link.sh"
    });
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(&in_repo, &symlink_path).is_ok();
    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_file(&in_repo, &symlink_path).is_ok();
    if created {
        let mut board = TestBoard::new(repo.clone(), home.clone());
        board.set_pref(PREF_COMMAND, &symlink_path.to_string_lossy());
        board.set_pref(PREF_TARGET, "local");
        let err = load_config(&board).unwrap_err();
        assert!(
            err.to_string().contains("inside the repository"),
            "expected symlink-into-repo rejection: {err:#}"
        );
    }

    // Dangling symlink must also be refused at load_config rather than falling back.
    let dangling_target = outside.join("gone.exe");
    let dangling_link = outside.join(if cfg!(windows) {
        "dangling.exe"
    } else {
        "dangling.sh"
    });
    #[cfg(unix)]
    let dangling_created = std::os::unix::fs::symlink(&dangling_target, &dangling_link).is_ok();
    #[cfg(windows)]
    let dangling_created =
        std::os::windows::fs::symlink_file(&dangling_target, &dangling_link).is_ok();
    if dangling_created {
        let mut board = TestBoard::new(repo, home);
        board.set_pref(PREF_COMMAND, &dangling_link.to_string_lossy());
        board.set_pref(PREF_TARGET, "local");
        assert!(
            load_config(&board).is_err(),
            "dangling symlink vault.command must be rejected"
        );
    }
}

#[cfg(windows)]
#[test]
fn obsidian_rejects_windows_ads_colon_in_note_name() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    fs::write(vault_dir.join("note.md"), "# Note").unwrap();

    let ads_link = ObsidianLink {
        folder: vault_dir,
        note: "note.md:stream.md".to_owned(),
    };
    let err = resolve_note_path(&ads_link).unwrap_err();
    assert!(
        err.to_string().contains("':'"),
        "expected Windows ADS rejection: {err:#}"
    );
}

#[test]
fn obsidian_prompt_context_caps_frontmatter_title_and_tags() {
    let tmp = TempDir::new().unwrap();
    let vault_dir = tmp.path().join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let huge_title = "T".repeat(10_000);
    let huge_tags = (0..200)
        .map(|i| format!("tag-{i:04}-payload"))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        vault_dir.join("big-fm.md"),
        format!("---\ntitle: {huge_title}\ntags: [{huge_tags}]\n---\nShort body.\n"),
    )
    .unwrap();

    let ctx = obsidian_prompt_context(
        &ObsidianLink {
            folder: vault_dir,
            note: "big-fm.md".to_owned(),
        },
        Some("2026-12-21T00:00:00Z"),
    )
    .unwrap();
    assert!(ctx.frontmatter_title.as_deref().unwrap().chars().count() <= 201);
    assert!(ctx.frontmatter_tags.join(", ").chars().count() <= 300);
    assert!(ctx.block.len() < 2_000, "block grew unbounded: {}", ctx.block.len());
}
