//! The real binary over real stdio.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn binary_speaks_mcp_on_stdout_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kubeconfig");
    k9rs_fakeapi::write_kubeconfig(&path, "http://127.0.0.1:1").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_k9rs-mcp"))
        .arg("--kubeconfig")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for msg in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_contexts","arguments":{}}}"#,
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for id in [1, 2] {
        let line = lines.next().unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], id, "{v}");
        assert!(v["result"].is_object(), "{v}");
    }
    drop(stdin); // EOF ends the server.
    assert!(child.wait().unwrap().success());
}

#[test]
fn unknown_context_fails_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kubeconfig");
    k9rs_fakeapi::write_kubeconfig(&path, "http://127.0.0.1:1").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_k9rs-mcp"))
        .arg("--kubeconfig")
        .arg(&path)
        .args(["--context", "nope"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope"));
}
