use serde_json::Value;
use std::process::Command;

fn fms() -> Command {
    Command::new(env!("CARGO_BIN_EXE_fms"))
}

#[test]
fn version_and_help_exit_zero() {
    let out = fms().arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("fms "));

    let empty = fms().output().unwrap();
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("Usage:"));
}

#[test]
fn doctor_json_emits_rust_native_environment() {
    let empty_home = tempfile::tempdir().unwrap();
    let home_str = empty_home.path().to_str().unwrap();
    let out = fms()
        .args(["doctor", "--json"])
        .env_clear()
        .env("HOME", home_str)
        .env("XDG_DATA_HOME", home_str)
        .env("XDG_CONFIG_HOME", home_str)
        .output()
        .unwrap();
    assert!(out.status.success());
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    let runtime = payload["runtime"].as_str().unwrap();
    let version = runtime.strip_prefix("rust ").expect("runtime prefix");
    assert!(
        !version.trim().is_empty() && version != "unknown",
        "expected non-empty rustc version in runtime, got: {runtime:?}"
    );
    assert!(payload.get("python").is_none());
    assert_eq!(payload["zstd"]["available"], true);
    assert_eq!(payload["zstd"]["native"], true);
    assert_eq!(payload["zstd"]["backend"], "ruzstd");
    assert!(payload["stores"].is_array());
}

#[test]
fn resume_forbids_json_combined_with_exec() {
    let out = fms()
        .args(["resume", "claude-code:abcd1234", "--json", "--exec"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--exec cannot be combined with --json"));
}

#[test]
fn unknown_harness_suggests_close_match_and_planned_explains_status() {
    let typo = fms()
        .args(["search", "--harness", "claud"])
        .output()
        .unwrap();
    assert_eq!(typo.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&typo.stderr);
    assert!(stderr.contains("Did you mean:"), "stderr was: {stderr}");

    let planned = fms()
        .args(["search", "--harness", "cline-vscode"])
        .output()
        .unwrap();
    assert_eq!(planned.status.code(), Some(2));
    let p_err = String::from_utf8_lossy(&planned.stderr);
    assert!(p_err.contains("planned but not implemented yet"));
}
