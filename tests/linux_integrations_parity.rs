//! Linux parity integration tests for Add-on System v2, providers/panels, and measurement.
//!
//! Uses disposable temporary homes/projects only; never touches user data or starts real providers.
#![cfg(unix)]

use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");
const GROK_RELAY: &str = env!("CARGO_BIN_EXE_entomatica-grok");

/// Creates a temporary directory on an executable filesystem (target/test-tmp), so test scripts
/// remain runnable on hardened Linux hosts where `/tmp` is mounted `noexec`.
fn exec_tempdir(prefix: &str) -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp");
    fs::create_dir_all(&base).expect("create target/test-tmp");
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&base)
        .expect("create exec tempdir")
}

fn clean_cmd(bin: &str, ento_home: &Path, user_home: &Path, project: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(project)
        .env("ENTOMATICA_HOME", ento_home)
        .env("HOME", user_home)
        .env("ENTOMATICA_HORIZON_DIR", ento_home.join("horizon"));
    for k in [
        "ENTOMATICA_PROJECT",
        "ENTOMATICA_TASK",
        "ENTOMATICA_ATTEMPT",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GROK_HOME",
        "NVM_DIR",
        "NVM_BIN",
        "FNM_DIR",
    ] {
        cmd.env_remove(k);
    }
    cmd
}

fn run_json(ento_home: &Path, user_home: &Path, project: &Path, args: &[&str]) -> Value {
    let out = clean_cmd(CLI, ento_home, user_home, project)
        .args(args)
        .output()
        .expect("spawn entomatica");
    assert!(
        out.status.success(),
        "entomatica {:?} failed ({:?}):\nstdout: {}\nstderr: {}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from {:?}: {e}\nstdout: {}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn platform_target() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

fn pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some((_, rest)) = stat.rsplit_once(')') {
            if let Some(state) = rest.split_whitespace().next() {
                if matches!(state, "Z" | "X") {
                    return false;
                }
            }
        }
        return true;
    }
    // SAFETY: signal 0 probes existence only.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[test]
fn addons_bus_clean_shutdown_removes_bus_json_and_socket_and_enforces_singleton() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let ento_home = root.join("ento");
    let user_home = root.join("user");
    let project = root.join("proj");
    fs::create_dir_all(&user_home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let bus = clean_cmd(CLI, &ento_home, &user_home, &project)
        .args(["addons", "bus"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn addons bus");

    let bus_json = ento_home.join("addons").join("bus.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let info: Value = loop {
        if let Ok(raw) = fs::read_to_string(&bus_json) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                break val;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for bus.json");
        thread::sleep(Duration::from_millis(25));
    };

    let endpoint = info["endpoint"].as_str().expect("endpoint string");
    assert!(endpoint.starts_with('/'), "expected Unix filesystem socket, got {endpoint}");
    assert!(Path::new(endpoint).exists(), "socket file missing at {endpoint}");
    assert!(info["process_start"].as_u64().is_some(), "bus.json must record process_start");
    assert_eq!(info["pid"].as_u64(), Some(u64::from(bus.id())));

    // A second concurrent `addons bus` must be rejected by bus.lock.
    let second = clean_cmd(CLI, &ento_home, &user_home, &project)
        .args(["addons", "bus"])
        .output()
        .expect("spawn second bus");
    assert!(!second.status.success(), "second concurrent bus should fail");

    // Cleanly stop the bus via SIGINT and verify BOTH bus.json and the socket file are removed.
    // SAFETY: sending SIGINT to our own spawned child process.
    unsafe {
        libc::kill(bus.id() as libc::pid_t, libc::SIGINT);
    }
    let output = bus.wait_with_output().expect("wait bus");
    assert!(
        output.status.success(),
        "bus did not exit cleanly: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!bus_json.exists(), "stale bus.json remained after clean Unix shutdown");
    assert!(!Path::new(endpoint).exists(), "stale Unix socket remained after clean shutdown");
}

#[test]
fn addons_install_preserves_readonly_helper_exec_exposes_vsc3_fields_and_cleans_runtime_on_uninstall() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let ento_home = root.join("ento");
    let user_home = root.join("user");
    let project = root.join("proj");
    let bundle = root.join("bundle");
    fs::create_dir_all(&user_home).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(bundle.join("ui")).unwrap();
    fs::create_dir_all(bundle.join("helpers")).unwrap();

    fs::write(bundle.join("ui/main.html"), b"<html><body>panel</body></html>").unwrap();
    let helper = bundle.join("helpers/check.sh");
    fs::write(&helper, b"#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o555)).unwrap();

    fs::write(
        bundle.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": 2,
            "id": "example.vsc3-check",
            "name": "VSC3 Check",
            "version": "0.2.0",
            "description": "Verifies VSC-3 fields, helper +x, and uninstall cleanup",
            "publisher": { "name": "Test Pub", "ed25519": null },
            "mode": "companion",
            "requires": ["telemetry.lifecycle", "ui.panel"],
            "optional": ["ui.slots"],
            "ui": {
                "panels": [{ "id": "overview", "title": "Overview", "entry": "ui/main.html", "placement": "tab" }],
                "slots": [{ "id": "badge", "mount": "bar.pill" }]
            },
            "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
        }))
        .unwrap(),
    )
    .unwrap();

    let bundle_str = bundle.to_string_lossy().into_owned();
    let installed = run_json(&ento_home, &user_home, &project, &["addons", "install", &bundle_str]);
    assert_eq!(installed["id"], "example.vsc3-check");

    let list = run_json(&ento_home, &user_home, &project, &["addons", "list"]);
    let item = list["addons"]
        .as_array()
        .and_then(|arr| arr.iter().find(|a| a["id"] == "example.vsc3-check"))
        .expect("addon in list");
    assert_eq!(item["requires"], json!(["telemetry.lifecycle", "ui.panel"]));
    assert_eq!(item["optional"], json!(["ui.slots"]));
    assert_eq!(item["panels"][0]["entry"], "ui/main.html");
    assert_eq!(item["slots"][0]["mount"], "bar.pill");
    let install_dir = PathBuf::from(item["install_dir"].as_str().expect("install_dir in list"));
    assert!(install_dir.is_dir());

    // Read-only 0o555 helper script kept +x (0o700).
    let helper_mode = fs::symlink_metadata(install_dir.join("helpers/check.sh"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(helper_mode, 0o700);

    // `addons status <id>` exposes all VSC-3 fields needed by `open-panel` and `enable`.
    let status = run_json(&ento_home, &user_home, &project, &["addons", "status", "example.vsc3-check"]);
    assert_eq!(status["name"], "VSC3 Check");
    assert_eq!(status["requires"], json!(["telemetry.lifecycle", "ui.panel"]));
    assert_eq!(status["optional"], json!(["ui.slots"]));
    assert_eq!(status["panels"][0]["entry"], "ui/main.html");
    assert_eq!(status["slots"][0]["id"], "badge");
    assert_eq!(status["install_dir"], item["install_dir"]);

    // Uninstall removes runtime/<id>.json as well as bundle & grants.
    let rt_json = ento_home.join("addons/runtime/example.vsc3-check.json");
    fs::create_dir_all(rt_json.parent().unwrap()).unwrap();
    fs::write(&rt_json, b"{}").unwrap();
    assert!(rt_json.exists());

    let uninstalled = run_json(&ento_home, &user_home, &project, &["addons", "uninstall", "example.vsc3-check"]);
    assert_eq!(uninstalled["uninstalled"], true);
    assert!(!rt_json.exists(), "runtime/<id>.json was left behind after uninstall");
}

#[test]
fn addons_supervisor_cli_kills_surviving_pgid_descendant_and_reconciles_post_start_crash() {
    let tmp = exec_tempdir("int-sup-");
    let root = tmp.path().canonicalize().unwrap();
    let ento_home = root.join("ento");
    let user_home = root.join("user");
    let project = root.join("proj");
    fs::create_dir_all(&user_home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let target = platform_target();
    let pid_file = root.join("pids.txt");
    let bundle1 = root.join("bundle-pgid");
    let rel1 = format!("bin/{target}/worker");
    fs::create_dir_all(bundle1.join(&rel1).parent().unwrap()).unwrap();
    fs::write(
        bundle1.join(&rel1),
        format!(
            "#!/bin/sh\n\
             (trap '' TERM; sleep 60) &\n\
             child=$!\n\
             printf '%s %s\\n' \"$$\" \"$child\" > \"{}\"\n\
             trap 'exit 0' TERM\n\
             while :; do sleep 1; done\n",
            pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(bundle1.join(&rel1), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        bundle1.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": 2,
            "id": "example.cli-pgid",
            "name": "CLI PGID",
            "version": "0.1.0",
            "description": "PGID teardown CLI test",
            "publisher": { "name": "Test", "ed25519": null },
            "mode": "bundle",
            "entry": { target: rel1 },
            "requires": ["telemetry.lifecycle"],
            "optional": [],
            "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
        }))
        .unwrap(),
    )
    .unwrap();

    let b1 = bundle1.to_string_lossy().into_owned();
    run_json(&ento_home, &user_home, &project, &["addons", "install", &b1]);
    run_json(
        &ento_home,
        &user_home,
        &project,
        &["addons", "enable", "example.cli-pgid", "--grant", "telemetry.lifecycle"],
    );
    let started = run_json(&ento_home, &user_home, &project, &["addons", "start", "example.cli-pgid"]);
    assert_eq!(started["state"], "running");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut child_pid = None;
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&pid_file) {
            let nums: Vec<u32> = raw.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if nums.len() == 2 {
                child_pid = Some(nums[1]);
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    let child_pid = child_pid.expect("descendant pid written");
    assert!(pid_alive(child_pid));

    let stopped = run_json(&ento_home, &user_home, &project, &["addons", "stop", "example.cli-pgid"]);
    assert_eq!(stopped["was_running"], true);
    assert_eq!(stopped["forced"], true);
    let dead_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < dead_deadline && pid_alive(child_pid) {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!pid_alive(child_pid), "TERM-ignoring descendant survived addons stop");

    // Second bundle crashes shortly AFTER `addons start` CLI has exited.
    let bundle2 = root.join("bundle-crash");
    let rel2 = format!("bin/{target}/crasher");
    fs::create_dir_all(bundle2.join(&rel2).parent().unwrap()).unwrap();
    fs::write(
        bundle2.join(&rel2),
        "#!/bin/sh\nsleep 0.15\necho 'fatal: crashed-after-start' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(bundle2.join(&rel2), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        bundle2.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": 2,
            "id": "example.cli-crash",
            "name": "CLI Crash",
            "version": "0.1.0",
            "description": "Crash reconciliation test",
            "publisher": { "name": "Test", "ed25519": null },
            "mode": "bundle",
            "entry": { target: rel2 },
            "requires": ["telemetry.lifecycle"],
            "optional": [],
            "storage": { "requested": false, "retention_options": ["volatile"], "default_retention": "volatile" }
        }))
        .unwrap(),
    )
    .unwrap();

    let b2 = bundle2.to_string_lossy().into_owned();
    run_json(&ento_home, &user_home, &project, &["addons", "install", &b2]);
    run_json(
        &ento_home,
        &user_home,
        &project,
        &["addons", "enable", "example.cli-crash", "--grant", "telemetry.lifecycle"],
    );
    let started2 = run_json(&ento_home, &user_home, &project, &["addons", "start", "example.cli-crash"]);
    let crash_pid = started2["pid"].as_u64().expect("pid") as u32;

    let wait_exit = Instant::now() + Duration::from_secs(3);
    while Instant::now() < wait_exit && pid_alive(crash_pid) {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!pid_alive(crash_pid));

    let st = run_json(&ento_home, &user_home, &project, &["addons", "status", "example.cli-crash"]);
    assert_eq!(st["state"], "faulted");
    assert_eq!(st["running"], false);
    assert!(
        st["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("crashed-after-start")),
        "expected stderr crash reason in last_error, got: {st}"
    );
}

#[test]
fn grok_relay_discovers_local_bin_and_doctor_discovers_nvm_with_empty_path() {
    let tmp = exec_tempdir("int-cli-");
    let root = tmp.path().canonicalize().unwrap();
    let ento_home = root.join("ento");
    let user_home = root.join("user");
    let project = root.join("proj");
    fs::create_dir_all(&project).unwrap();

    // Place fake `grok` in ~/.local/bin (NOT ~/.grok/bin) and fake `codex` in ~/.nvm/versions/node/v22.14.0/bin.
    let local_bin = user_home.join(".local/bin");
    fs::create_dir_all(&local_bin).unwrap();
    let fake_grok = local_bin.join("grok");
    fs::write(&fake_grok, "#!/bin/sh\necho GROK_LOCAL_BIN_OK\n").unwrap();
    fs::set_permissions(&fake_grok, fs::Permissions::from_mode(0o755)).unwrap();

    let nvm_bin = user_home.join(".nvm/versions/node/v22.14.0/bin");
    fs::create_dir_all(&nvm_bin).unwrap();
    let fake_codex = nvm_bin.join("codex");
    fs::write(&fake_codex, "#!/bin/sh\necho CODEX_NVM_OK\n").unwrap();
    fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755)).unwrap();

    // Run `entomatica-grok --version` with empty PATH; pass-through must locate ~/.local/bin/grok.
    let out = clean_cmd(GROK_RELAY, &ento_home, &user_home, &project)
        .env("PATH", "")
        .arg("--version")
        .output()
        .expect("run entomatica-grok");
    assert!(
        out.status.success(),
        "entomatica-grok failed with empty PATH: {:?}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("GROK_LOCAL_BIN_OK"),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Run `entomatica doctor --json` with empty PATH and verify nvm `codex` and ~/.local/bin `grok` are located.
    let doc_out = clean_cmd(CLI, &ento_home, &user_home, &project)
        .env("PATH", "")
        .args(["doctor", "--json"])
        .output()
        .expect("run doctor");
    assert!(
        doc_out.status.success(),
        "doctor failed: {:?}\nstderr: {}",
        doc_out.status,
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc: Value = serde_json::from_slice(&doc_out.stdout).expect("doctor JSON");
    let doc_str = doc.to_string();
    assert!(
        doc_str.contains("v22.14.0/bin/codex"),
        "doctor did not find nvm codex: {doc}"
    );
    assert!(
        doc_str.contains(".local/bin/grok"),
        "doctor did not find ~/.local/bin/grok: {doc}"
    );
}
