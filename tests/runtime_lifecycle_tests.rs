//! Process-boundary lifecycle tests for `engram-server` and `engram-cli` (Etapa B: V-06, V-07).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use engram::storage::StorageLock;
use tempfile::TempDir;

const READY_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(unix)]
#[test]
fn v06_server_acquires_storage_lock_before_creating_or_migrating_database() {
    let temp = TempDir::new().expect("tempdir");
    let db_dir = temp.path().join("nested");
    let db_path = db_dir.join("locked-before-open.db");
    let db_path_str = db_path.to_string_lossy().into_owned();

    // Acquire singleton lock via an unnormalized relative-segment alias BEFORE db_path exists.
    let alias_path = temp
        .path()
        .join("nested")
        .join("..")
        .join("nested")
        .join("locked-before-open.db");
    let held_lock = StorageLock::acquire(&alias_path.to_string_lossy(), "holder-test")
        .expect("acquire initial lock");
    assert!(
        !db_path.exists(),
        "acquiring StorageLock alone must not create the SQLite database file"
    );

    // Spawn engram-server pointing at db_path. It must fail on StorageLock BEFORE Storage::open
    // creates or migrates `locked-before-open.db`.
    let mut cmd = Command::new(server_bin_path());
    cmd.env_clear();
    preserve_env(&mut cmd, "PATH");
    preserve_env(&mut cmd, "TMPDIR");
    preserve_env(&mut cmd, "HOME");
    let output = cmd
        .arg("--db-path")
        .arg(&db_path_str)
        .arg("--transport")
        .arg("stdio")
        .arg("--embedding-model")
        .arg("tfidf")
        .arg("--cleanup-interval-seconds")
        .arg("0")
        .arg("--embedding-drain-interval-seconds")
        .arg("0")
        .arg("--compression-interval-seconds")
        .arg("0")
        .stdin(Stdio::null())
        .output()
        .expect("run competing engram-server");

    assert!(
        !output.status.success(),
        "competing server must fail while StorageLock is held"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("already locked"),
        "expected lock contention error, got stderr:\n{stderr}"
    );
    assert!(
        !db_path.exists(),
        "server must not open, create, or migrate SQLite DB before acquiring StorageLock"
    );

    drop(held_lock);
}

#[cfg(unix)]
#[test]
fn v06_cli_mutating_maintenance_respects_storage_lock_while_readonly_status_remains_allowed() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("cli-lock.db");
    let db_str = db_path.to_string_lossy().into_owned();

    // Seed database cleanly first, then hold StorageLock to simulate a live server.
    {
        let _storage = engram::storage::Storage::open(engram::types::StorageConfig {
            db_path: db_str.clone(),
            storage_mode: engram::types::StorageMode::Local,
            cloud_uri: None,
            encrypt_cloud: false,
            confidence_half_life_days: 30.0,
            auto_sync: false,
            sync_debounce_ms: 5000,
        })
        .expect("seed storage");
    }

    let _server_lock =
        StorageLock::acquire(&db_str, "engram-server").expect("simulate live server lock");

    // Read-only `maintenance status --json` must remain allowed while server holds StorageLock.
    let ro = run_cli(&db_str, &["maintenance", "status", "--json"]);
    assert!(
        ro.status.success(),
        "read-only CLI status should succeed alongside live server lock; stderr:\n{}",
        String::from_utf8_lossy(&ro.stderr)
    );

    // Mutating `maintenance compact --apply` must fail closed on StorageLock!
    let rw = run_cli(&db_str, &["maintenance", "compact", "--apply"]);
    assert!(
        !rw.status.success(),
        "mutating maintenance compact --apply must refuse while server holds StorageLock"
    );
    let rw_stderr = String::from_utf8_lossy(&rw.stderr);
    assert!(
        rw_stderr.contains("already locked"),
        "expected StorageLock contention message, got:\n{rw_stderr}"
    );
}

#[test]
fn v07_transport_both_stdio_eof_triggers_coordinated_http_and_daemon_shutdown() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("both-mode.db");
    let db_str = db_path.to_string_lossy().into_owned();
    let port = pick_loopback_port();

    let mut cmd = Command::new(server_bin_path());
    cmd.env_clear();
    preserve_env(&mut cmd, "PATH");
    preserve_env(&mut cmd, "TMPDIR");
    preserve_env(&mut cmd, "HOME");
    cmd.arg("--db-path")
        .arg(&db_str)
        .arg("--transport")
        .arg("both")
        .arg("--http-bind-address")
        .arg("127.0.0.1")
        .arg("--http-port")
        .arg(port.to_string())
        // Long background intervals prove daemons wake immediately on shutdown signal
        // rather than blocking on std::thread::sleep(3600).
        .arg("--cleanup-interval-seconds")
        .arg("3600")
        .arg("--embedding-drain-interval-seconds")
        .arg("3600")
        .arg("--compression-interval-seconds")
        .arg("3600")
        .arg("--embedding-model")
        .arg("tfidf")
        .env("RUST_LOG", "engram=info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn engram-server --transport both");
    let child_stdin = child.stdin.take().expect("piped stdin");
    let logs = Arc::new(Mutex::new(String::new()));
    let mut reader_handles = Vec::new();
    if let Some(out) = child.stdout.take() {
        reader_handles.push(spawn_reader(out, Arc::clone(&logs)));
    }
    if let Some(err) = child.stderr.take() {
        reader_handles.push(spawn_reader(err, Arc::clone(&logs)));
    }

    wait_for_log(
        &mut child,
        &logs,
        &format!("HTTP transport listening on 127.0.0.1:{port}"),
        READY_TIMEOUT,
    );

    // Verify HTTP /health is serving before closing stdio.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect HTTP /health");
    stream
        .write_all(
            format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .expect("write /health");
    let mut health_resp = String::new();
    stream
        .read_to_string(&mut health_resp)
        .expect("read /health");
    assert!(
        health_resp.starts_with("HTTP/1.1 200"),
        "unexpected /health response: {health_resp}"
    );

    // Close stdin -> stdio reaches EOF -> must coordinate shutdown of HTTP + daemons quickly.
    let shutdown_started = Instant::now();
    drop(child_stdin);

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exit_status = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            exit_status = Some(status);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    if exit_status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "engram-server --transport both did not shut down within 5s after stdio EOF; logs:\n{}",
            logs.lock().unwrap()
        );
    }

    let status = exit_status.unwrap();
    for handle in reader_handles {
        let _ = handle.join();
    }
    let captured_logs = logs.lock().unwrap().clone();
    assert!(
        status.success(),
        "expected clean exit on stdio EOF in Both mode, got {status}; logs:\n{captured_logs}"
    );
    assert!(
        captured_logs.contains("Coordinated runtime shutdown complete"),
        "expected coordinated shutdown completion log; logs:\n{captured_logs}"
    );
    assert!(
        shutdown_started.elapsed() < Duration::from_secs(4),
        "coordinated shutdown took too long: {:?}",
        shutdown_started.elapsed()
    );

    // Singleton lock must be cleanly released after shutdown.
    let reacquired = StorageLock::acquire(&db_str, "post-shutdown-probe");
    assert!(
        reacquired.is_ok(),
        "StorageLock must be free after clean server shutdown"
    );
}

#[cfg(unix)]
#[test]
fn p05_transport_both_sigterm_with_open_stdin_shuts_down_and_releases_lock() {
    let temp = TempDir::new().expect("tempdir");
    let db_path = temp.path().join("both-sigterm.db");
    let db_str = db_path.to_string_lossy().into_owned();
    let port = pick_loopback_port();

    let mut cmd = Command::new(server_bin_path());
    cmd.env_clear();
    preserve_env(&mut cmd, "PATH");
    preserve_env(&mut cmd, "TMPDIR");
    preserve_env(&mut cmd, "HOME");
    cmd.arg("--db-path")
        .arg(&db_str)
        .arg("--transport")
        .arg("both")
        .arg("--http-bind-address")
        .arg("127.0.0.1")
        .arg("--http-port")
        .arg(port.to_string())
        .arg("--cleanup-interval-seconds")
        .arg("3600")
        .arg("--embedding-drain-interval-seconds")
        .arg("3600")
        .arg("--compression-interval-seconds")
        .arg("3600")
        .arg("--embedding-model")
        .arg("tfidf")
        .env("RUST_LOG", "engram=info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn engram-server --transport both");
    // Deliberately keep stdin OPEN while sending SIGTERM!
    let _keep_stdin_open = child.stdin.take().expect("piped stdin");
    let logs = Arc::new(Mutex::new(String::new()));
    let mut reader_handles = Vec::new();
    if let Some(out) = child.stdout.take() {
        reader_handles.push(spawn_reader(out, Arc::clone(&logs)));
    }
    if let Some(err) = child.stderr.take() {
        reader_handles.push(spawn_reader(err, Arc::clone(&logs)));
    }

    wait_for_log(
        &mut child,
        &logs,
        &format!("HTTP transport listening on 127.0.0.1:{port}"),
        READY_TIMEOUT,
    );

    // Send SIGTERM to the server while stdin remains open.
    let pid = child.id() as libc::pid_t;
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(rc, 0, "failed to send SIGTERM to pid {pid}");

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut exit_status = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            exit_status = Some(status);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    if exit_status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "engram-server --transport both hung on SIGTERM while stdin remained open; logs:\n{}",
            logs.lock().unwrap()
        );
    }

    let status = exit_status.unwrap();
    drop(_keep_stdin_open);
    for handle in reader_handles {
        let _ = handle.join();
    }
    let captured_logs = logs.lock().unwrap().clone();
    assert!(
        status.success(),
        "expected clean exit on SIGTERM in Both mode, got {status}; logs:\n{captured_logs}"
    );
    assert!(
        captured_logs.contains("Coordinated runtime shutdown complete"),
        "expected coordinated shutdown log; logs:\n{captured_logs}"
    );

    let reacquired = StorageLock::acquire(&db_str, "post-sigterm-probe");
    assert!(
        reacquired.is_ok(),
        "StorageLock must be free after SIGTERM shutdown in Both mode"
    );
}

fn run_cli(db_path: &str, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(cli_bin_path());
    cmd.env_clear();
    preserve_env(&mut cmd, "PATH");
    preserve_env(&mut cmd, "TMPDIR");
    preserve_env(&mut cmd, "HOME");
    cmd.arg("--db-path").arg(db_path).args(args);
    cmd.output().expect("run engram-cli")
}

fn spawn_reader(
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

fn wait_for_log(child: &mut Child, logs: &Arc<Mutex<String>>, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if logs.lock().unwrap().contains(needle) {
            return;
        }
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!(
                "server exited early ({status}) waiting for '{needle}'; logs:\n{}",
                logs.lock().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(30));
    }
    panic!(
        "timed out waiting for '{needle}'; logs:\n{}",
        logs.lock().unwrap()
    );
}

fn preserve_env(cmd: &mut Command, key: &str) {
    if let Some(val) = std::env::var_os(key) {
        cmd.env(key, val);
    }
}

fn pick_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback port 0");
    listener.local_addr().expect("local addr").port()
}

fn server_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_engram-server")
        .map(PathBuf::from)
        .expect("CARGO_BIN_EXE_engram-server must be built")
}

fn cli_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_engram-cli")
        .map(PathBuf::from)
        .expect("CARGO_BIN_EXE_engram-cli must be built")
}
