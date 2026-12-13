#![cfg(feature = "pdf")]

#[cfg(not(target_os = "macos"))]
use std::io::Write;
use std::process::{Command, Stdio};
#[cfg(not(target_os = "macos"))]
use std::time::{Duration, Instant};

fn worker() -> Command {
    let path = std::env::var_os("CARGO_BIN_EXE_engram-pdf-worker")
        .expect("Cargo must expose the packaged PDF worker to integration tests");
    let mut command = Command::new(path);
    // The worker sets RLIMIT_FSIZE to 0, so a coverage-instrumented build is
    // killed by SIGXFSZ when it writes its .profraw at exit (exit 153 with an
    // empty stderr in the CI Coverage job). Its profile can never be written
    // under that limit anyway; discard it. Ignored by non-instrumented builds.
    command.env("LLVM_PROFILE_FILE", "/dev/null");
    command
}

/// On macOS the worker fails closed at startup because a hard process memory
/// limit (RLIMIT_AS) cannot be enforced; extraction-path tests only run where
/// the sandbox is enforceable.
#[cfg(target_os = "macos")]
#[test]
fn worker_fails_closed_on_macos_without_hard_memory_limit() {
    let output = worker()
        .args(["--max-pages", "200", "--max-text-bytes", "2097152"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("worker output");

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("hard process memory limit"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn worker_extracts_valid_pdf_with_bounded_protocol() {
    let pdf = include_bytes!("fixtures/pdf/valid.pdf");
    let mut child = worker()
        .args(["--max-pages", "200", "--max-text-bytes", "2097152"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("worker should spawn");

    child
        .stdin
        .take()
        .expect("worker stdin")
        .write_all(pdf)
        .expect("write fixture");
    let output = child.wait_with_output().expect("worker output");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    assert_eq!(payload["sections"][0]["page"], 1);
    assert!(payload["sections"][0]["content"]
        .as_str()
        .is_some_and(|text| text.contains("Engram PDF fixture")));
}

fn assert_worker_rejected_compression_bomb(status_ok: bool, stdout: &[u8]) {
    assert!(stdout.len() <= 4096, "worker output exceeded 4096 bytes");
    if status_ok {
        let payload: serde_json::Value =
            serde_json::from_slice(stdout).expect("worker must emit valid JSON on clean exit");
        assert!(
            payload["sections"].as_array().is_some_and(Vec::is_empty),
            "compression bomb must not emit sections: {payload}"
        );
        assert!(
            payload["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("PDF extraction failed")
                    || msg.contains("PDF parsing failed")),
            "compression bomb must report a typed PDF error: {payload}"
        );
    }
}

#[test]
fn compression_bomb_rejection_contract_validates_structured_error_and_hard_kill() {
    assert_worker_rejected_compression_bomb(false, b"");
    assert_worker_rejected_compression_bomb(
        true,
        br#"{"sections":[],"error":"Invalid input: PDF extraction failed: stream decompression exceeded memory limit"}"#,
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn worker_rejects_compression_bomb_within_a_wall_clock_budget() {
    let pdf = include_bytes!("fixtures/pdf/compression-bomb.pdf");
    let started = Instant::now();
    let mut child = worker()
        .args(["--max-pages", "200", "--max-text-bytes", "2097152"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("worker should spawn");

    child
        .stdin
        .take()
        .expect("worker stdin")
        .write_all(pdf)
        .expect("write fixture");
    let output = child.wait_with_output().expect("worker output");

    assert!(started.elapsed() < Duration::from_secs(10));
    assert_worker_rejected_compression_bomb(output.status.success(), &output.stdout);
}
