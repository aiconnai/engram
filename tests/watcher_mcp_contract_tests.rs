//! End-to-end MCP contract tests between `engram-watcher` and `engram-server` (`/v1/mcp`).
//!
//! Verifies V-01..V-03 across the real process boundary so JSON-RPC method routing,
//! authentication, HTTP 200 error envelopes, and persisted SQLite state cannot drift.
#![cfg(feature = "watcher")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
static WATCHER_CONTRACT_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn v01_watcher_persists_file_event_through_real_server_v1_mcp() {
    let _guard = WATCHER_CONTRACT_LOCK.lock().expect("watcher test lock");
    let temp = TempDir::new().expect("tempdir");
    let raw_watch_dir = temp.path().join("watched");
    std::fs::create_dir_all(&raw_watch_dir).expect("create watch_dir");
    let watch_dir = std::fs::canonicalize(&raw_watch_dir).expect("canonicalize watch_dir");

    let port = pick_loopback_port();
    let api_key = "watcher-contract-secret";
    let mut server = ManagedProcess::spawn_server(&temp, port, Some(api_key));
    server.wait_for_log(
        &format!("HTTP transport listening on 127.0.0.1:{port}"),
        READY_TIMEOUT,
    );

    let cfg_path = temp.path().join("watcher.toml");
    let toml_cfg = format!(
        r#"
engram_url = "http://127.0.0.1:{port}"
api_key = "{api_key}"
workspace = "watcher"

[file_watcher]
enabled = true
paths = [{watch_path:?}]
extensions = ["md"]
debounce_ms = 50

[browser]
enabled = false

[app_focus]
enabled = false
"#,
        watch_path = watch_dir.to_string_lossy()
    );
    std::fs::write(&cfg_path, toml_cfg).expect("write watcher.toml");

    let mut watcher = ManagedProcess::spawn_watcher(&cfg_path);
    watcher.wait_for_log("File system watcher thread started", READY_TIMEOUT);
    thread::sleep(Duration::from_millis(300));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found_memories: Vec<Value> = Vec::new();
    let mut attempt = 0u32;
    while Instant::now() < deadline {
        if !watcher
            .logs_snapshot()
            .contains("Firing debounced file event")
            && attempt.is_multiple_of(5)
        {
            let note_path = watch_dir.join(format!("observation-{attempt}.md"));
            std::fs::write(
                &note_path,
                "# Observation\nWatcher end-to-end test payload\n",
            )
            .expect("write watched file");
        }
        attempt += 1;
        let resp = http_post_json(
            port,
            "/v1/mcp",
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "memory_list",
                    "arguments": {
                        "workspace": "watcher",
                        "limit": 10
                    }
                }
            }),
            Some(api_key),
        );
        if resp.status == 200 {
            if let Ok(parsed) = serde_json::from_str::<Value>(&resp.body) {
                if let Some(text) = parsed
                    .pointer("/result/content/0/text")
                    .and_then(Value::as_str)
                {
                    if let Ok(payload) = serde_json::from_str::<Value>(text) {
                        let items_opt = payload
                            .as_array()
                            .or_else(|| payload.get("memories").and_then(Value::as_array));
                        if let Some(items) = items_opt {
                            if !items.is_empty() {
                                found_memories = items.clone();
                                break;
                            }
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    let watcher_logs = watcher.logs_snapshot();
    assert!(
        !found_memories.is_empty(),
        "expected watcher file event to persist a memory in workspace 'watcher' via /v1/mcp; watcher logs:\n{watcher_logs}"
    );
    assert_eq!(found_memories[0]["workspace"], "watcher");
}

#[test]
fn v02_watcher_does_not_claim_success_when_unauthorized_or_rejected() {
    let _guard = WATCHER_CONTRACT_LOCK.lock().expect("watcher test lock");
    let temp = TempDir::new().expect("tempdir");
    let raw_watch_dir = temp.path().join("watched");
    std::fs::create_dir_all(&raw_watch_dir).expect("create watch_dir");
    let watch_dir = std::fs::canonicalize(&raw_watch_dir).expect("canonicalize watch_dir");

    let port = pick_loopback_port();
    // Anonymous loopback server only permits ReadOnly on workspace "default",
    // so tools/call memory_create on workspace "watcher" returns HTTP 200 with isError=true
    // (or HTTP 403/permission_denied). Watcher MUST NOT log "Memory created successfully".
    let mut server = ManagedProcess::spawn_server(&temp, port, None);
    server.wait_for_log(
        &format!("HTTP transport listening on 127.0.0.1:{port}"),
        READY_TIMEOUT,
    );

    let cfg_path = temp.path().join("watcher-unauth.toml");
    let toml_cfg = format!(
        r#"
engram_url = "http://127.0.0.1:{port}"
workspace = "watcher"

[file_watcher]
enabled = true
paths = [{watch_path:?}]
extensions = ["md"]
debounce_ms = 50

[browser]
enabled = false

[app_focus]
enabled = false
"#,
        watch_path = watch_dir.to_string_lossy()
    );
    std::fs::write(&cfg_path, toml_cfg).expect("write watcher-unauth.toml");

    let mut watcher = ManagedProcess::spawn_watcher(&cfg_path);
    watcher.wait_for_log("File system watcher thread started", READY_TIMEOUT);
    thread::sleep(Duration::from_millis(300));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_rejection_log = false;
    let mut attempt = 0u32;
    while Instant::now() < deadline {
        let logs = watcher.logs_snapshot();
        if !logs.contains("Firing debounced file event") && attempt.is_multiple_of(5) {
            std::fs::write(
                watch_dir.join(format!("denied-{attempt}.md")),
                "should be rejected\n",
            )
            .expect("write denied.md");
        }
        attempt += 1;
        assert!(
            !logs.contains("Memory created successfully"),
            "watcher falsely logged success on rejected/unauthorized call:\n{logs}"
        );
        if logs.contains("rejected")
            || logs.contains("non-2xx")
            || logs.contains("MCP tool error")
            || logs.contains("JSON-RPC error")
        {
            saw_rejection_log = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    assert!(
        saw_rejection_log,
        "expected watcher to log explicit failure for rejected request; logs:\n{}",
        watcher.logs_snapshot()
    );
}

struct ManagedProcess {
    child: Child,
    logs: Arc<Mutex<String>>,
    _readers: Vec<thread::JoinHandle<()>>,
}

impl ManagedProcess {
    fn spawn_server(temp: &TempDir, port: u16, api_key: Option<&str>) -> Self {
        let db_path = temp.path().join("watcher-contract.db");
        let mut cmd = Command::new(server_bin_path());
        cmd.env_clear();
        preserve_env(&mut cmd, "PATH");
        preserve_env(&mut cmd, "TMPDIR");
        preserve_env(&mut cmd, "HOME");
        cmd.arg("--db-path")
            .arg(db_path)
            .arg("--transport")
            .arg("http")
            .arg("--http-bind-address")
            .arg("127.0.0.1")
            .arg("--http-port")
            .arg(port.to_string())
            .arg("--embedding-model")
            .arg("tfidf")
            .arg("--cleanup-interval-seconds")
            .arg("0")
            .arg("--embedding-drain-interval-seconds")
            .arg("0")
            .arg("--compression-interval-seconds")
            .arg("0")
            .env("RUST_LOG", "engram=info")
            .env("ENGRAM_TOOL_TIER", "all")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(key) = api_key {
            cmd.arg("--http-api-key").arg(key);
        }
        Self::from_command(cmd)
    }

    fn spawn_watcher(cfg_path: &std::path::Path) -> Self {
        let mut cmd = Command::new(watcher_bin_path());
        cmd.env_clear();
        preserve_env(&mut cmd, "PATH");
        preserve_env(&mut cmd, "TMPDIR");
        preserve_env(&mut cmd, "HOME");
        cmd.arg("--config")
            .arg(cfg_path)
            .arg("--verbose")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Self::from_command(cmd)
    }

    fn from_command(mut cmd: Command) -> Self {
        let mut child = cmd.spawn().expect("spawn binary");
        let logs = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_log_reader(stdout, logs.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_log_reader(stderr, logs.clone()));
        }
        Self {
            child,
            logs,
            _readers: readers,
        }
    }

    fn logs_snapshot(&self) -> String {
        self.logs.lock().expect("logs lock").clone()
    }

    fn wait_for_log(&mut self, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.logs_snapshot().contains(needle) {
                return;
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "process exited early ({status}) while waiting for '{needle}'; logs:\n{}",
                    self.logs_snapshot()
                );
            }
            thread::sleep(Duration::from_millis(40));
        }
        panic!(
            "timed out waiting for '{needle}'; logs:\n{}",
            self.logs_snapshot()
        );
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_log_reader(
    stream: impl Read + Send + 'static,
    logs: Arc<Mutex<String>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(mut guard) = logs.lock() {
                        guard.push_str(&line);
                    }
                }
            }
        }
    })
}

fn preserve_env(cmd: &mut Command, key: &str) {
    if let Some(val) = std::env::var_os(key) {
        cmd.env(key, val);
    }
}

fn pick_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind port 0");
    listener.local_addr().expect("local addr").port()
}

struct RawHttpResponse {
    status: u16,
    body: String,
}

fn http_post_json(port: u16, path: &str, payload: Value, bearer: Option<&str>) -> RawHttpResponse {
    let body = serde_json::to_vec(&payload).expect("serialize json");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect server");
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok();
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok();

    let auth_header = bearer
        .map(|k| format!("Authorization: Bearer {k}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{auth_header}Connection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).expect("write headers");
    stream.write_all(&body).expect("write body");

    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read response");
    let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    RawHttpResponse {
        status,
        body: resp_body.to_string(),
    }
}

fn server_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_engram-server")
        .map(PathBuf::from)
        .expect("CARGO_BIN_EXE_engram-server must be built for integration test")
}

fn watcher_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_engram-watcher")
        .map(PathBuf::from)
        .expect("CARGO_BIN_EXE_engram-watcher must be built for integration test")
}
