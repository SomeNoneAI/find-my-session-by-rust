use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

fn run_mcp_session(bin: &str, args: &[&str], input: &str) -> Vec<Value> {
    let empty_home = tempfile::tempdir().unwrap();
    let home_str = empty_home.path().to_str().unwrap();
    let mut child = Command::new(bin)
        .args(args)
        .env_clear()
        .env("HOME", home_str)
        .env("XDG_DATA_HOME", home_str)
        .env("XDG_CONFIG_HOME", home_str)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp binary");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "mcp exited {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

#[test]
fn both_fms_mcp_and_find_my_session_binaries_speak_stdio_jsonrpc() {
    let payload = concat!(
        "not-json\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"doctor\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"search_sessions\",\"arguments\":{\"harness\":\"cline-vscode\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"bogus/method\"}\n",
    );

    for (bin, args) in [
        (env!("CARGO_BIN_EXE_fms"), &["mcp"][..]),
        (env!("CARGO_BIN_EXE_find-my-session"), &[][..]),
    ] {
        let responses = run_mcp_session(bin, args, payload);
        assert_eq!(responses.len(), 5);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["result"]["protocolVersion"], "2025-06-18");

        let doctor_text = responses[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        let doctor_json: Value = serde_json::from_str(doctor_text).unwrap();
        assert_eq!(doctor_json["zstd"]["backend"], "ruzstd");

        // Planned harness returns tool isError: true rather than a JSON-RPC protocol error
        assert_eq!(responses[3]["result"]["isError"], true);
        assert_eq!(responses[4]["error"]["code"], -32601);
    }
}
