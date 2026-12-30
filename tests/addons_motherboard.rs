//! End-to-end integration test for the Entomatica Add-on Motherboard v2:
//! links a cross-platform Node.js add-on, starts it via `entomatica addons start` (which
//! auto-spawns the detached `entomatica addons bus` daemon), connects over real IPC, verifies
//! `control.announce_surface`, wildcard `snapshot` -> `subscribe(cut_cursor)`, live `LivePump`
//! events, `addons list`/`status` live telemetry, and clean shutdown.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_entomatica");

fn run_cli(project: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(CLI)
        .current_dir(project)
        .env("ENTOMATICA_HOME", home)
        .env("ENTOMATICA_PROJECT", project)
        .env_remove("ENTOMATICA_TASK")
        .env_remove("ENTOMATICA_ATTEMPT")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run entomatica CLI")
}

fn run_json(project: &Path, home: &Path, args: &[&str]) -> Value {
    let out = run_cli(project, home, args);
    assert!(
        out.status.success(),
        "entomatica {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from entomatica {:?}: {e}\n{}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn find_node() -> Option<PathBuf> {
    let out = Command::new("node").arg("--version").output().ok()?;
    out.status.success().then(|| PathBuf::from("node"))
}

struct BusCleanup {
    home: PathBuf,
    node: PathBuf,
}

impl Drop for BusCleanup {
    fn drop(&mut self) {
        let bus_json = self.home.join("addons").join("bus.json");
        if !bus_json.exists() {
            return;
        }
        let script = r#"
            const fs = require('node:fs');
            const net = require('node:net');
            const info = JSON.parse(fs.readFileSync(process.argv[1], 'utf8'));
            const endpoint = process.platform === 'win32' && !info.endpoint.startsWith('\\\\.\\pipe\\')
                ? '\\\\.\\pipe\\' + info.endpoint
                : info.endpoint;
            const sock = net.createConnection(endpoint);
            let step = 0;
            let buf = '';
            sock.on('connect', () => {
                sock.write(JSON.stringify({
                    id: 'h', method: 'hello',
                    params: { protocol: 2, token: info.token, addon_id: 'entomatica.control', nonce: 'c' }
                }) + '\n');
            });
            sock.on('data', (chunk) => {
                buf += chunk.toString('utf8');
                let idx;
                while ((idx = buf.indexOf('\n')) !== -1) {
                    buf = buf.slice(idx + 1);
                    if (step === 0) {
                        step = 1;
                        sock.write(JSON.stringify({ id: 's', method: 'shutdown', params: {} }) + '\n');
                    } else {
                        sock.end();
                        process.exit(0);
                    }
                }
            });
            setTimeout(() => process.exit(0), 2000);
        "#;
        let _ = Command::new(&self.node)
            .args(["-e", script])
            .arg(&bus_json)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // Wait briefly for bus.json removal.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && bus_json.exists() {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn addons_motherboard_cli_link_start_live_pump_and_stop_end_to_end() {
    let Some(node) = find_node() else {
        return;
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let raw_root = tmp.path().canonicalize().expect("canon");
    let root = raw_root
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .map_or(raw_root.clone(), PathBuf::from);
    let home = root.join("home");
    let project = root.join("project");
    let addon_dir = root.join("spatial-addon");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(addon_dir.join("ui")).unwrap();

    let _cleanup = BusCleanup {
        home: home.clone(),
        node: node.clone(),
    };

    // 1. Initialize & trust a disposable board.
    let init_out = run_cli(&project, &home, &["init", "2"]);
    assert!(init_out.status.success(), "init failed: {}", String::from_utf8_lossy(&init_out.stderr));
    let trust_out = run_cli(&project, &home, &["trust"]);
    assert!(trust_out.status.success(), "trust failed: {}", String::from_utf8_lossy(&trust_out.stderr));

    // 2. Verify `addons describe` advertises `link`.
    let desc = run_json(&project, &home, &["addons", "describe"]);
    assert_eq!(desc["protocol"], 2);
    assert!(desc["operations"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "link")));

    // 3. Create a linked Node.js add-on that connects to ENTOMATICA_ADDON_BUS, announces a
    //    surface URL, takes a wildcard snapshot, subscribes using cut_cursor, and records every
    //    live event it receives into $ENTOMATICA_ADDON_DATA_DIR/events.jsonl.
    let addon_js = r#"
        const fs = require('node:fs');
        const path = require('node:path');
        const net = require('node:net');

        const busFile = process.env.ENTOMATICA_ADDON_BUS;
        const addonId = process.env.ENTOMATICA_ADDON_ID;
        const dataDir = process.env.ENTOMATICA_ADDON_DATA_DIR;
        const logFile = path.join(dataDir, 'events.jsonl');

        function log(obj) {
            fs.appendFileSync(logFile, JSON.stringify(obj) + '\n');
        }

        const info = JSON.parse(fs.readFileSync(busFile, 'utf8'));
        const endpoint = process.platform === 'win32' && !info.endpoint.startsWith('\\\\.\\pipe\\')
            ? '\\\\.\\pipe\\' + info.endpoint
            : info.endpoint;
        const sock = net.createConnection(endpoint);
        let buf = '';
        let reqSeq = 1;
        const pending = new Map();

        function rpc(method, params) {
            const id = 'r' + (reqSeq++);
            return new Promise((resolve, reject) => {
                pending.set(id, { resolve, reject });
                sock.write(JSON.stringify({ id, method, params }) + '\n');
            });
        }

        sock.on('data', (chunk) => {
            buf += chunk.toString('utf8');
            let idx;
            while ((idx = buf.indexOf('\n')) !== -1) {
                const line = buf.slice(0, idx);
                buf = buf.slice(idx + 1);
                if (!line.trim()) continue;
                const msg = JSON.parse(line);
                if (msg.id && pending.has(msg.id)) {
                    const p = pending.get(msg.id);
                    pending.delete(msg.id);
                    if (msg.error) p.reject(msg.error);
                    else p.resolve(msg.result);
                } else if (msg.method === 'event') {
                    log(msg.params);
                    rpc('ack', { stream: msg.params.stream, seq: msg.params.seq }).catch(() => {});
                }
            }
        });

        sock.on('connect', async () => {
            try {
                const h = await rpc('hello', {
                    protocol: 2,
                    token: info.token,
                    addon_id: addonId,
                    version: '2.0.0',
                    mode: 'hybrid',
                    nonce: 'n1'
                });
                log({ phase: 'hello', boards: h.boards.length });
                await rpc('control.announce_surface', { web_url: 'http://127.0.0.1:44123/' });
                const snap = await rpc('snapshot', { board_id: '*', topic: 'board.tasks', limit: 50 });
                log({ phase: 'snapshot', count: snap.records.length, cut: snap.cut_cursor });
                const sub = await rpc('subscribe', {
                    board_id: '*',
                    topics: ['board.tasks', 'board.activity'],
                    cursor: snap.cut_cursor
                });
                log({ phase: 'subscribed', stream: sub.stream });
            } catch (err) {
                console.error('addon error:', err);
                process.exit(1);
            }
        });

        process.on('SIGTERM', () => {
            sock.end();
            process.exit(0);
        });
    "#;
    fs::write(addon_dir.join("addon.js"), addon_js).unwrap();
    fs::write(addon_dir.join("ui/page.html"), "<!doctype html><html><body>ok</body></html>").unwrap();
    fs::write(
        addon_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 2,
            "id": "example.e2e-monitor",
            "name": "E2E Monitor",
            "version": "2.0.0",
            "description": "End-to-end motherboard test add-on.",
            "publisher": { "name": "Example", "ed25519": null },
            "mode": "hybrid",
            "entry": { "node": "addon.js" },
            "requires": ["board.tasks", "board.activity", "board.multi", "ui.panel"],
            "optional": [],
            "ui": {
                "panels": [{
                    "id": "monitor",
                    "title": "E2E Monitor",
                    "entry": "ui/page.html",
                    "placements": ["floating", "tab"],
                    "default_placement": "floating"
                }]
            },
            "storage": {
                "requested": true,
                "retention_options": ["volatile", "30d"],
                "default_retention": "30d"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 4. Link + enable (without --board / --all-boards -> defaults cleanly to All).
    let linked = run_json(&project, &home, &["addons", "link", addon_dir.to_str().unwrap()]);
    assert_eq!(linked["linked"], true);

    let enabled = run_json(
        &project,
        &home,
        &[
            "addons",
            "enable",
            "example.e2e-monitor",
            "--grant",
            "board.tasks",
            "--grant",
            "board.activity",
            "--grant",
            "board.multi",
            "--grant",
            "ui.panel",
            "--auto-start",
            "--keep",
            "30d",
        ],
    );
    assert_eq!(enabled["enabled"], true);
    assert_eq!(enabled["board_scope"]["kind"], "all");

    // 5. Start the add-on -> auto-spawns detached `addons bus` and launches Node.js add-on!
    let started = run_json(&project, &home, &["addons", "start", "example.e2e-monitor"]);
    assert_eq!(started["state"], "running");
    assert_eq!(started["bus_running"], true);

    // 6. Wait for add-on to connect, announce web_url, snapshot, and subscribe.
    let log_file = home.join("addons/data/example.e2e-monitor/events.jsonl");
    let ready_deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < ready_deadline {
        if let Ok(raw) = fs::read_to_string(&log_file) {
            if raw.contains("\"phase\":\"subscribed\"") {
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    let raw_before = fs::read_to_string(&log_file).expect("addon events.jsonl created");
    assert!(raw_before.contains("\"phase\":\"subscribed\""), "addon did not subscribe: {raw_before}");

    // 7. Check `addons status` and `addons list` report live connected + web_url!
    let st = run_json(&project, &home, &["addons", "status", "example.e2e-monitor"]);
    assert_eq!(st["running"], true);
    assert_eq!(st["connected"], true);
    assert_eq!(st["web_url"], "http://127.0.0.1:44123/");
    assert_eq!(st["linked"], true);

    let listed = run_json(&project, &home, &["addons", "list"]);
    let item = listed["addons"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["id"] == "example.e2e-monitor"))
        .expect("addon in list");
    assert_eq!(item["state"], "running");
    assert_eq!(item["connected"], true);
    assert_eq!(item["web_url"], "http://127.0.0.1:44123/");

    // 8. Add a real task to the board -> LivePump automatically pushes live board.tasks event!
    let add_out = run_cli(
        &project,
        &home,
        &["add", "Ship live motherboard", "--provider", "claude"],
    );
    assert!(add_out.status.success(), "add failed: {}", String::from_utf8_lossy(&add_out.stderr));

    let ev_deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_live_task = false;
    while Instant::now() < ev_deadline {
        if let Ok(raw) = fs::read_to_string(&log_file) {
            if raw.contains("\"topic\":\"board.tasks\"") && raw.contains("Ship live motherboard") {
                saw_live_task = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saw_live_task,
        "expected LivePump to push live board.tasks upsert to Node add-on; log:\n{}",
        fs::read_to_string(&log_file).unwrap_or_default()
    );

    // 9. Stop the add-on cleanly via CLI -> bus supervisor stops it and clears web_url.
    let stopped = run_json(&project, &home, &["addons", "stop", "example.e2e-monitor"]);
    assert_eq!(stopped["stopped"], true);

    let st_after = run_json(&project, &home, &["addons", "status", "example.e2e-monitor"]);
    assert_eq!(st_after["running"], false);
    assert_eq!(st_after["state"], "stopped");
}
