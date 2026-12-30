//! Linux core parity integration tests covering:
//! - CORE-1: SIGINT is never left SIG_IGN in held session children
//! - CORE-2: `entomatica watch` restores termios cleanly on SIGTERM
//! - CORE-4: Unquoted POSIX backslash escapes cannot bypass `fence::bypass_hazard`
//! - CORE-5/6/15: Linux PID recycling checks, `antigravity` /proc classification, Codex non-interactive
//!   subcommand filtering, and `ENTOMATICA_HOME` sign-in discovery
//! - CORE-11: PGID SIGKILL escalation when a held session leader exits on SIGTERM while spawning a
//!   SIGTERM-ignoring process-group member
//! - CORE-13: `setup` restricts pre-existing `.entomatica` (0700) and `board.sqlite3` (0600)
//! - CORE-14: `resolve_asana_token` honors explicit `sources` without injecting `secret-tool`
//! - CORE-16: `entomatica refine` handles SIGTERM gracefully (kills child tree & closes receipt)
//! - PKG-13: `entomatica vault show --json` emits valid JSON when unconfigured

#![cfg(target_os = "linux")]

use entomatica::context_store::{resolve_asana_token, TokenSource};
use entomatica::discover::{
    discover_sessions, discover_sessions_with_liveness, DiscoverConfig, FoundProvider, Tombstones,
};
use entomatica::fence;
use entomatica::setup;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

struct Env {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Env {
    fn new(prefix: &str) -> Self {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch");
        fs::create_dir_all(&scratch).unwrap();
        let temp = tempfile::Builder::new().prefix(prefix).tempdir_in(scratch).unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("project")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("user")).unwrap();
        let env = Self { _temp: temp, root };
        env.ok(&["init", "4"]);
        env
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI);
        c.current_dir(self.root.join("project"))
            .env("ENTOMATICA_HOME", self.root.join("home"))
            .env("ENTOMATICA_HORIZON_DIR", self.root.join("horizon"))
            .env("HOME", self.root.join("user"))
            .env("USERPROFILE", self.root.join("user"))
            .env_remove("ENTOMATICA_PROJECT")
            .env_remove("ENTOMATICA_TASK")
            .env_remove("ENTOMATICA_ATTEMPT")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("GROK_HOME")
            .args(args);
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(
            out.status.success(),
            "command {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn proc_alive_non_zombie(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else { return false };
    !matches!(rest.split_whitespace().next(), Some("Z" | "X") | None)
}

// ---- CORE-1: held session children never inherit SIG_IGN on SIGINT

#[test]
fn held_session_resets_ignored_sigint_to_default() {
    let env = Env::new("core1-sigint-");
    env.ok(&["add", "--place", "held", "Check SIGINT disposition"]);
    let out_file = env.root.join("project").join("sigign.txt");
    let tmp_file = env.root.join("project").join("sigign.tmp");
    let script = format!(
        "grep '^SigIgn:' /proc/$$/status > '{}' && mv '{}' '{}'",
        tmp_file.display(),
        tmp_file.display(),
        out_file.display()
    );

    // Simulate spawning `entomatica start` from a parent that has SIGINT = SIG_IGN.
    let mut cmd = env.cmd(&["start", "1", "--detach", "--", "sh", "-c", &script]);
    // SAFETY: signal(SIGINT, SIG_IGN) is async-signal-safe in child before exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            Ok(())
        });
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while !out_file.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let content = fs::read_to_string(&out_file).expect("sigign.txt should be written");
    let hex = content
        .split_whitespace()
        .nth(1)
        .expect("SigIgn hex mask");
    let mask = u64::from_str_radix(hex, 16).expect("valid hex mask");
    let sigint_bit = 1u64 << (libc::SIGINT - 1);
    assert_eq!(
        mask & sigint_bit,
        0,
        "child inherited SIGINT=SIG_IGN (SigIgn={hex})"
    );
}

// ---- CORE-2: `entomatica watch` restores termios raw mode on SIGTERM

#[test]
fn watch_restores_termios_on_sigterm() {
    let env = Env::new("core2-watch-");
    let (mut master, mut slave) = (-1i32, -1i32);
    // SAFETY: openpty writes valid FDs on success.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed");

    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: owned file descriptor.
                unsafe { libc::close(self.0); }
            }
        }
    }
    let _master_guard = Fd(master);
    let slave_guard = Fd(slave);

    // Ensure canonical + echo mode is enabled initially.
    let mut initial: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(master, &mut initial) }, 0);
    initial.c_lflag |= libc::ICANON | libc::ECHO;
    assert_eq!(unsafe { libc::tcsetattr(master, libc::TCSANOW, &initial) }, 0);

    let slave_fd = slave_guard.0;
    let mut cmd = env.cmd(&["watch"]);
    cmd.env("TERM", "xterm-256color")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: async-signal-safe session & stdio setup in child before exec.
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave_fd, 0);
            libc::dup2(slave_fd, 1);
            libc::dup2(slave_fd, 2);
            if slave_fd > 2 {
                libc::close(slave_fd);
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn entomatica watch");
    drop(slave_guard);

    // Wait for ratatui::try_init() to put the PTY into raw mode (ECHO/ICANON cleared).
    let raw_deadline = Instant::now() + Duration::from_secs(5);
    let mut entered_raw = false;
    while Instant::now() < raw_deadline {
        let mut cur: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(master, &mut cur) } == 0
            && (cur.c_lflag & (libc::ICANON | libc::ECHO)) == 0
        {
            entered_raw = true;
            break;
        }
        if let Ok(Some(st)) = child.try_wait() {
            panic!("watch exited before entering raw mode: {st}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(entered_raw, "watch never entered raw mode on PTY");

    // Send SIGTERM and verify watch exits with 128 + SIGTERM and restores termios.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < exit_deadline, "watch did not exit after SIGTERM");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(128 + libc::SIGTERM));

    let mut after: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(master, &mut after) }, 0);
    assert_ne!(
        after.c_lflag & libc::ICANON,
        0,
        "ICANON was not restored after SIGTERM"
    );
    assert_ne!(
        after.c_lflag & libc::ECHO,
        0,
        "ECHO was not restored after SIGTERM"
    );
}

// ---- CORE-4: POSIX unquoted backslash escapes cannot bypass bypass_hazard

#[test]
fn fence_blocks_unquoted_bash_backslash_bypasses() {
    for cmd in [
        r#"echo \" ; rm -rf /"#,
        r#"echo \' ; rm -rf /"#,
        r#"echo C:\" ; rm -rf /"#,
        r#"echo C:\' ; rm -rf /"#,
        r#"echo a=C:\" ; rm -rf /"#,
        r#"echo C:\\" " ; rm -rf /"#,
        r#"echo "C:\" " ; rm -rf /"#,
        r#"echo "C:\";echo " ; rm -rf /"#,
        r#"echo "$(echo \) ; rm -rf /)""#,
        r"r\m -rf /",
        r"c\at .env",
        r"cat .e\nv",
        r"cat \.env",
        r"g\it push --force",
        r"g\it push -f origin main",
    ] {
        assert!(
            fence::bypass_hazard(cmd).is_some(),
            "expected bypass_hazard to block: {cmd}"
        );
    }
    assert_eq!(fence::bypass_hazard(r"echo foo\; bar"), None);
    assert_eq!(fence::bypass_hazard("rm -rf build"), None);
}

// ---- CORE-5, CORE-6, CORE-15: Linux discover PID recycling, /proc classification, ENTOMATICA_HOME

#[test]
fn discover_linux_rejects_recycled_pids_and_matches_antigravity_and_codex_subcommands() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let my_pid = std::process::id();

    // 1. Stale Claude & Grok session files reusing our live PID but with old startedAt -> must be rejected.
    let claude_dir = root.join("claude");
    fs::create_dir_all(claude_dir.join("sessions")).unwrap();
    fs::write(
        claude_dir.join("sessions").join(format!("{my_pid}.json")),
        json!({
            "pid": my_pid,
            "sessionId": "stale-claude-recycled-1",
            "cwd": repo.to_string_lossy(),
            "startedAt": (now_secs.saturating_sub(3600)) * 1000,
            "status": "busy"
        })
        .to_string(),
    )
    .unwrap();

    let grok_dir = root.join("grok");
    fs::create_dir_all(&grok_dir).unwrap();
    fs::write(
        grok_dir.join("active_sessions.json"),
        json!([{
            "pid": my_pid,
            "session_id": "stale-grok-recycled-1",
            "cwd": repo.to_string_lossy(),
            "started_at": now_secs.saturating_sub(3600)
        }])
        .to_string(),
    )
    .unwrap();

    let cfg_recycled = DiscoverConfig {
        claude_dirs: vec![claude_dir],
        grok_homes: vec![grok_dir],
        proc_dir: None,
        own_pids: HashSet::new(), // allow checking my_pid explicitly
        ..DiscoverConfig::default()
    };
    let report = discover_sessions(&repo, &cfg_recycled, &HashSet::new(), &Tombstones::new());
    assert!(
        report.sessions.is_empty(),
        "recycled Claude/Grok sessions must be rejected: {:?}",
        report.sessions
    );

    // 2. Synthetic /proc scan: native `antigravity` binary is discovered, while `node .../codex.js exec` is skipped.
    let fake_proc = root.join("proc");
    let agy_store = root.join(".gemini").join("antigravity");
    let conv_db = agy_store.join("conversations").join("conv-agy-linux-1.db");
    fs::create_dir_all(conv_db.parent().unwrap()).unwrap();
    fs::write(&conv_db, b"db").unwrap();

    let p_agy = fake_proc.join("42001");
    fs::create_dir_all(p_agy.join("fd")).unwrap();
    fs::write(p_agy.join("comm"), "antigravity\n").unwrap();
    fs::write(p_agy.join("cmdline"), b"/usr/bin/antigravity\0").unwrap();
    fs::write(p_agy.join("cwd"), repo.to_string_lossy().as_bytes()).unwrap();
    fs::write(
        p_agy.join("stat"),
        "42001 (antigravity) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0\n",
    )
    .unwrap();
    fs::write(p_agy.join("fd").join("7"), conv_db.to_string_lossy().as_bytes()).unwrap();

    let codex_home = root.join("codex");
    let rollout = codex_home
        .join("sessions")
        .join("2026")
        .join("12")
        .join("29")
        .join("rollout-2026-12-29T00-00-00-019b1111-2222-7333-8444-555566667777.jsonl");
    fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    fs::write(
        &rollout,
        format!(
            "{}\n",
            json!({
                "type": "session_meta",
                "payload": {
                    "id": "019b1111-2222-7333-8444-555566667777",
                    "source": "cli",
                    "cwd": repo.to_string_lossy()
                }
            })
        ),
    )
    .unwrap();

    let p_codex = fake_proc.join("42002");
    fs::create_dir_all(p_codex.join("fd")).unwrap();
    fs::write(p_codex.join("comm"), "node\n").unwrap();
    fs::write(
        p_codex.join("cmdline"),
        b"node\0/usr/lib/node_modules/@openai/codex/bin/codex.js\0exec\0one-shot\0",
    )
    .unwrap();
    fs::write(p_codex.join("cwd"), repo.to_string_lossy().as_bytes()).unwrap();
    fs::write(
        p_codex.join("stat"),
        "42002 (node) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12346 0 0\n",
    )
    .unwrap();
    fs::write(p_codex.join("fd").join("9"), rollout.to_string_lossy().as_bytes()).unwrap();

    let cfg_proc = DiscoverConfig {
        codex_homes: vec![codex_home],
        proc_dir: Some(fake_proc),
        ..DiscoverConfig::default()
    };
    let found = discover_sessions_with_liveness(
        &repo,
        &cfg_proc,
        &HashSet::new(),
        &Tombstones::new(),
        |_| true,
    );
    assert_eq!(found.sessions.len(), 1, "expected only antigravity: {:?}", found.sessions);
    assert_eq!(found.sessions[0].provider, FoundProvider::Antigravity);
    assert_eq!(found.sessions[0].session_id, "conv-agy-linux-1");
}

// ---- CORE-11: PGID SIGKILL kills late-spawned SIGTERM-ignoring member even if leader exited on SIGTERM

#[test]
fn stop_kills_pgid_survivor_after_leader_exits_on_sigterm() {
    let env = Env::new("core11-pgid-");
    env.ok(&["add", "--place", "held", "PGID survivor test"]);
    let ready_file = env.root.join("project").join("ready.txt");
    let late_tmp = env.root.join("project").join("late.tmp");
    let late_file = env.root.join("project").join("late.pid");

    // When the leader receives SIGTERM, its trap spawns a brand-new SIGTERM-ignoring child in the
    // SAME process group, atomically writes its PID, and exits 0 immediately!
    let script = format!(
        "trap '(trap \"\" TERM; sleep 60) & echo $! > \"{}\" && mv \"{}\" \"{}\" ; exit 0' TERM; echo ok > \"{}\"; while :; do sleep 0.05; done",
        late_tmp.display(),
        late_tmp.display(),
        late_file.display(),
        ready_file.display()
    );
    env.ok(&["start", "1", "--detach", "--", "sh", "-c", &script]);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready_file.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(ready_file.is_file(), "held session never became ready");

    env.ok(&["stop", "1"]);

    // Wait briefly for late.pid to be flushed and verify the late-spawned child was SIGKILLed.
    let deadline = Instant::now() + Duration::from_secs(3);
    while !late_file.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    if let Ok(raw) = fs::read_to_string(&late_file) {
        if let Ok(late_pid) = raw.trim().parse::<i32>() {
            let kill_deadline = Instant::now() + Duration::from_secs(3);
            while proc_alive_non_zombie(late_pid) && Instant::now() < kill_deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            let still_alive = proc_alive_non_zombie(late_pid);
            if still_alive {
                unsafe { libc::kill(late_pid, libc::SIGKILL); }
            }
            assert!(
                !still_alive,
                "late-spawned PGID child {late_pid} survived stop after leader exited on SIGTERM"
            );
        }
    }
}

// ---- CORE-13: setup restricts pre-existing .entomatica (0700) and board.sqlite3 (0600)

#[test]
fn setup_restricts_preexisting_board_dir_and_sqlite_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    let state = repo.join(".entomatica");
    fs::create_dir_all(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(state.join("checks.json"), "{}\n").unwrap();

    let report = setup::setup_workspace(&repo, None, true).unwrap();
    assert!(report.board_initialized);

    let dir_mode = fs::symlink_metadata(&state).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, ".entomatica dir must be 0700, got {:o}", dir_mode);

    let db_path = state.join("board.sqlite3");
    let db_mode = fs::symlink_metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600, "board.sqlite3 must be 0600, got {:o}", db_mode);
}

// ---- CORE-14: resolve_asana_token respects explicit sources without invoking secret-tool

#[test]
fn resolve_asana_token_does_not_inject_secret_tool_for_explicit_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let marker = tmp.path().join("secret-tool-called");
    let st = bin.join("secret-tool");
    fs::write(
        &st,
        format!("#!/bin/sh\necho called > '{}'\necho fake-secret-tool-pat\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&st, fs::Permissions::from_mode(0o755)).unwrap();

    let prev_path = std::env::var_os("PATH");
    let new_path = match &prev_path {
        Some(p) => format!("{}:{}", bin.display(), p.to_string_lossy()),
        None => bin.display().to_string(),
    };
    std::env::set_var("PATH", &new_path);
    let res = resolve_asana_token(&[TokenSource::Env(
        "ENTOMATICA_DEFINITELY_MISSING_ASANA_PAT_TEST".into(),
    )]);
    match prev_path {
        Some(p) => std::env::set_var("PATH", p),
        None => std::env::remove_var("PATH"),
    }

    assert!(res.is_err(), "missing explicit env source should fail, not call secret-tool");
    assert!(!marker.exists(), "secret-tool must not be invoked when not in explicit sources");
    assert!(
        TokenSource::default_sources().iter().any(|s| matches!(
            s,
            TokenSource::Command { program, .. } if program.as_os_str() == "secret-tool"
        )),
        "default_sources() should include secret-tool on Linux"
    );
}

// ---- CORE-16: helper (`refine`) traps SIGTERM via ctrlc termination feature, kills child tree & closes receipt

#[test]
fn refine_handles_sigterm_kills_child_tree_and_marks_receipt_cancelled() {
    let env = Env::new("core16-refine-");
    let bin = env.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let grandchild_tmp = env.root.join("grandchild.tmp");
    let grandchild_file = env.root.join("grandchild.pid");
    let fake_claude = bin.join("claude");
    fs::write(
        &fake_claude,
        format!(
            "#!/bin/sh\nsleep 60 &\necho $! > '{}' && mv '{}' '{}'\nwait\n",
            grandchild_tmp.display(),
            grandchild_tmp.display(),
            grandchild_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();

    let draft = env.root.join("draft.txt");
    fs::write(&draft, "Refactor the widget parser cleanly.").unwrap();

    let prev_path = std::env::var_os("PATH").unwrap_or_default();
    let path_with_bin = format!("{}:{}", bin.display(), prev_path.to_string_lossy());
    let mut child = env
        .cmd(&[
            "refine",
            "--provider",
            "claude",
            "--model",
            "haiku",
            "--effort",
            "low",
            "--draft-file",
            &draft.to_string_lossy(),
        ])
        .env("PATH", path_with_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn entomatica refine");

    let helpers_dir = env.root.join("project").join(".entomatica").join("helpers");
    let deadline = Instant::now() + Duration::from_secs(5);
    while (!grandchild_file.is_file() || !helpers_dir.is_dir()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(grandchild_file.is_file(), "fake claude never spawned grandchild");
    let gc_pid: i32 = fs::read_to_string(&grandchild_file).unwrap().trim().parse().unwrap();

    // Send SIGTERM to `entomatica refine`!
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < exit_deadline, "refine did not exit cleanly after SIGTERM");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(status.code(), Some(1), "cancelled refine returns exit code 1");

    // Grandchild must be terminated too.
    let gc_deadline = Instant::now() + Duration::from_secs(3);
    while proc_alive_non_zombie(gc_pid) && Instant::now() < gc_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let gc_alive = proc_alive_non_zombie(gc_pid);
    if gc_alive {
        unsafe { libc::kill(gc_pid, libc::SIGKILL); }
    }
    assert!(!gc_alive, "refine grandchild {gc_pid} survived SIGTERM");

    // Receipt must be finalized as cancelled (not stuck in running).
    let receipts: Vec<PathBuf> = fs::read_dir(&helpers_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    assert_eq!(receipts.len(), 1, "expected 1 receipt: {receipts:?}");
    let rec: Value = serde_json::from_str(&fs::read_to_string(&receipts[0]).unwrap()).unwrap();
    assert_eq!(rec["outcome"], "cancelled", "receipt was not closed cleanly: {rec}");
}

// ---- PKG-13: `entomatica vault show --json` emits valid JSON when unconfigured

#[test]
fn vault_show_json_emits_valid_json_when_unconfigured() {
    let env = Env::new("pkg13-vault-");
    let raw = env.ok(&["vault", "show", "--json"]);
    let parsed: Value = serde_json::from_str(&raw).expect("vault show --json must emit valid JSON");
    assert_eq!(parsed, json!({ "configured": false }));

    // Plain text mode without --json still prints human-readable guidance.
    let plain = env.ok(&["vault", "show"]);
    assert!(plain.contains("No vault configured"), "unexpected output: {plain}");
}
