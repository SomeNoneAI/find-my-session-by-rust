//! Differential testing harness comparing Python `fms` against Rust `fms`
//! on identical synthetic fixtures exported from the sibling `../find-my-session` repo.
//!
//! Runs automatically when the sibling Python repo exists (or override via `FMS_PY_REPO`).
//! Every harness promoted from `PLANNED` to `READY` in `fms-core::registry` is
//! automatically picked up for full command-by-command JSON diff verification.

use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

struct DiffEnv {
    _tmp: TempDir,
    py_exe: String,
    py_fms: PathBuf,
    rust_fms: PathBuf,
    env: HashMap<String, String>,
}

fn find_py_repo() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("FMS_PY_REPO") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            return Some(p);
        }
    }
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    let sibling = workspace_root.parent()?.join("find-my-session");
    if sibling.join("skills/find-my-session/scripts/fms").is_file() {
        Some(sibling)
    } else {
        None
    }
}

fn setup_diff_env() -> Option<DiffEnv> {
    let py_repo = find_py_repo()?;
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let exporter = workspace_root.join("tools/export_python_fixtures.py");
    let tmp = TempDir::new().expect("tempdir");

    let status = Command::new("python3")
        .arg(&exporter)
        .arg("--py-repo")
        .arg(&py_repo)
        .arg("--output")
        .arg(tmp.path())
        .status()
        .expect("run export_python_fixtures.py");
    assert!(status.success(), "fixture export failed");

    let env_text = std::fs::read_to_string(tmp.path().join("env.json")).unwrap();
    let env: HashMap<String, String> = serde_json::from_str(&env_text).unwrap();

    let meta_text = std::fs::read_to_string(tmp.path().join("meta.json")).unwrap();
    let meta: Value = serde_json::from_str(&meta_text).unwrap();

    Some(DiffEnv {
        _tmp: tmp,
        py_exe: meta["python_executable"].as_str().unwrap().to_string(),
        py_fms: PathBuf::from(meta["python_fms"].as_str().unwrap()),
        rust_fms: PathBuf::from(env!("CARGO_BIN_EXE_fms")),
        env,
    })
}

fn run_py(ctx: &DiffEnv, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(&ctx.py_exe)
        .arg(&ctx.py_fms)
        .args(args)
        .env_clear()
        .envs(&ctx.env)
        .output()
        .expect("run python fms");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_rust(ctx: &DiffEnv, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(&ctx.rust_fms)
        .args(args)
        .env_clear()
        .envs(&ctx.env)
        .output()
        .expect("run rust fms");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn assert_json_eq(ctx: &DiffEnv, args: &[&str]) -> Value {
    let (py_code, py_out, py_err) = run_py(ctx, args);
    let (rs_code, rs_out, rs_err) = run_rust(ctx, args);
    assert_eq!(
        rs_code, py_code,
        "exit code mismatch for {:?}\npy stderr: {py_err}\nrs stderr: {rs_err}",
        args
    );
    let py_json: Value = serde_json::from_str(&py_out)
        .unwrap_or_else(|e| panic!("py invalid json for {:?}: {e}\n{py_out}", args));
    let rs_json: Value = serde_json::from_str(&rs_out)
        .unwrap_or_else(|e| panic!("rs invalid json for {:?}: {e}\n{rs_out}", args));
    assert_eq!(
        rs_json,
        py_json,
        "JSON mismatch for {:?}\n--- PYTHON ---\n{}\n--- RUST ---\n{}",
        args,
        serde_json::to_string_pretty(&py_json).unwrap(),
        serde_json::to_string_pretty(&rs_json).unwrap(),
    );
    rs_json
}

#[test]
fn diff_harnesses_registry_metadata_matches_python() {
    let Some(ctx) = setup_diff_env() else {
        eprintln!("SKIPPED diff_harnesses_registry_metadata_matches_python: sibling ../find-my-session repo not found");
        return;
    };

    let (py_code, py_out, _) = run_py(&ctx, &["harnesses", "--json"]);
    let (rs_code, rs_out, _) = run_rust(&ctx, &["harnesses", "--json"]);
    assert_eq!(py_code, 0);
    assert_eq!(rs_code, 0);

    let py_rows: Vec<Value> = serde_json::from_str(&py_out).unwrap();
    let rs_rows: Vec<Value> = serde_json::from_str(&rs_out).unwrap();
    assert_eq!(rs_rows.len(), py_rows.len(), "harness count mismatch");

    let rs_by_name: HashMap<String, &Value> = rs_rows
        .iter()
        .map(|row| (row["name"].as_str().unwrap().to_string(), row))
        .collect();

    for py_row in &py_rows {
        let name = py_row["name"].as_str().unwrap();
        let rs_row = rs_by_name
            .get(name)
            .unwrap_or_else(|| panic!("harness `{name}` missing from Rust registry"));
        for field in ["name", "variants", "store", "aliases"] {
            assert_eq!(
                rs_row[field], py_row[field],
                "registry field `{field}` mismatch for harness {name}"
            );
        }
    }

    // Once all 22 harnesses are ported (only `cline-vscode` stays planned), assert exact registry order too.
    let rs_planned_count = rs_rows.iter().filter(|r| r["status"] == "planned").count();
    let py_planned_count = py_rows.iter().filter(|r| r["status"] == "planned").count();
    if rs_planned_count == py_planned_count {
        let py_names: Vec<&str> = py_rows
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        let rs_names: Vec<&str> = rs_rows
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(rs_names, py_names, "final registry order mismatch");
    }
}

#[test]
fn diff_mcp_protocol_and_tools_list_match_python() {
    let Some(ctx) = setup_diff_env() else {
        eprintln!("SKIPPED diff_mcp_protocol_and_tools_list_match_python: sibling ../find-my-session repo not found");
        return;
    };

    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"unknown_tool\",\"arguments\":{}}}\n",
    );

    let run_mcp = |cmd: &mut Command| -> Vec<Value> {
        let mut child = cmd
            .env_clear()
            .envs(&ctx.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mcp");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
    };

    let py_msgs = run_mcp(Command::new(&ctx.py_exe).arg(&ctx.py_fms).arg("mcp"));
    let rs_msgs = run_mcp(Command::new(&ctx.rust_fms).arg("mcp"));
    assert_eq!(
        rs_msgs, py_msgs,
        "MCP handshake / tools/list / error mismatch"
    );
}

#[test]
fn diff_all_ready_harnesses_against_python() {
    let Some(ctx) = setup_diff_env() else {
        eprintln!("SKIPPED diff_all_ready_harnesses_against_python: sibling ../find-my-session repo not found");
        return;
    };

    let (_, rs_out, _) = run_rust(&ctx, &["harnesses", "--json"]);
    let rs_rows: Vec<Value> = serde_json::from_str(&rs_out).unwrap();
    let ready: Vec<String> = rs_rows
        .into_iter()
        .filter(|r| r["status"] == "ready")
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();

    if ready.is_empty() {
        eprintln!("INFO: 0 ready adapters in M0 skeleton; per-harness diff loop activates automatically as M1-M4 adapters land.");
        return;
    }

    for harness in &ready {
        let _active = assert_json_eq(
            &ctx,
            &["search", "--harness", harness, "--limit", "0", "--json"],
        );
        let all = assert_json_eq(
            &ctx,
            &[
                "search",
                "--harness",
                harness,
                "--include-archived",
                "--limit",
                "0",
                "--json",
            ],
        );
        let _latest = assert_json_eq(&ctx, &["latest", "--harness", harness, "--json"]);
        let _stats = assert_json_eq(&ctx, &["stats", "--harness", harness, "--json"]);

        if let Some(items) = all.as_array() {
            for item in items {
                let sref = item["ref"].as_str().unwrap();
                assert_json_eq(&ctx, &["show", sref, "--format", "json"]);
                assert_json_eq(
                    &ctx,
                    &[
                        "show",
                        sref,
                        "--format",
                        "json",
                        "--messages",
                        "0",
                        "--no-todos",
                        "--no-tools",
                    ],
                );
                assert_json_eq(&ctx, &["prompts", sref, "--count", "--json"]);
                assert_json_eq(
                    &ctx,
                    &[
                        "prompts", sref, "--order", "oldest", "--limit", "2", "--offset", "0",
                        "--json",
                    ],
                );
                assert_json_eq(
                    &ctx,
                    &[
                        "prompts", sref, "--order", "newest", "--limit", "2", "--offset", "1",
                        "--json",
                    ],
                );
                assert_json_eq(&ctx, &["resume", sref, "--json"]);
            }
        }

        // Doctor store comparison (ignoring top-level Python vs Rust runtime metadata)
        let (py_code, py_doc_out, _) = run_py(
            &ctx,
            &["doctor", "--harness", harness, "--json", "--fingerprint"],
        );
        let (rs_code, rs_doc_out, _) = run_rust(
            &ctx,
            &["doctor", "--harness", harness, "--json", "--fingerprint"],
        );
        assert_eq!(rs_code, py_code);
        let py_doc: Value = serde_json::from_str(&py_doc_out).unwrap();
        let rs_doc: Value = serde_json::from_str(&rs_doc_out).unwrap();
        assert_eq!(
            rs_doc["stores"], py_doc["stores"],
            "doctor store mismatch for {harness}"
        );
    }
}
