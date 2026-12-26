//! The real binary serving Streamable HTTP on a real socket.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const TOKEN: &str = "test-token-0123456789";

struct Server {
    child: Child,
    addr: String,
    stderr: BufReader<std::process::ChildStderr>,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(dir: &Path) -> Command {
    let kubeconfig = dir.join("kubeconfig");
    k9rs_fakeapi::write_kubeconfig(&kubeconfig, "http://127.0.0.1:1").unwrap();
    k9rs_core::fs::write_atomic_private(&dir.join("token"), format!("{TOKEN}\n").as_bytes())
        .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_k9rs-mcp"));
    cmd.env("K9RS_STATE_DIR", dir)
        .arg("--kubeconfig")
        .arg(kubeconfig)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}

fn start(args: &[&str], token_file: bool) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = command(dir.path());
    cmd.args(args);
    if token_file {
        cmd.arg("--http-token-file").arg(dir.path().join("token"));
    }
    let mut child = cmd.spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let addr = line
        .split_once("http://")
        .and_then(|(_, rest)| rest.trim().strip_suffix("/mcp"))
        .unwrap_or_else(|| panic!("not listening: {line}"))
        .to_owned();
    Server {
        child,
        addr,
        stderr,
        _dir: dir,
    }
}

fn loopback() -> Server {
    start(&["--http", "127.0.0.1:0"], true)
}

/// Send one request and return `(status, lower-cased headers, body)`.
fn send(addr: &str, method: &str, headers: &[(&str, &str)], body: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut request = format!(
        "{method} /mcp HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(k, _)| *k == "Host") {
        let _ = write!(request, "Host: {addr}\r\n");
    }
    for (k, v) in headers {
        let _ = write!(request, "{k}: {v}\r\n");
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_lowercase(), body.to_owned())
}

/// `POST tools/list` with the given extra headers.
fn tools_list(addr: &str, extra: &[(&str, &str)]) -> (u16, String, String) {
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
        ("MCP-Protocol-Version", "2025-06-18"),
    ];
    headers.extend_from_slice(extra);
    send(
        addr,
        "POST",
        &headers,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
    )
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

#[test]
fn a_valid_token_lists_the_tools() {
    let server = loopback();
    let auth = bearer();
    let init = send(
        &server.addr,
        "POST",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Authorization", &auth),
        ],
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
    );
    assert_eq!(init.0, 200, "{init:?}");
    assert!(init.2.contains("\"k9rs-mcp\""), "{init:?}");

    let (status, head, body) = tools_list(&server.addr, &[("Authorization", &auth)]);
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let names: Vec<&str> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"get_resource"), "{names:?}");
    // Still read-only without --allow-write.
    assert!(!names.contains(&"delete"), "{names:?}");
    assert!(!head.contains("access-control-allow"), "{head}");
}

#[test]
fn a_missing_or_wrong_token_is_rejected() {
    let server = loopback();
    let wrong = format!("Bearer {TOKEN}x");
    let basic = format!("Basic {TOKEN}");
    let right = bearer();
    for headers in [
        vec![],
        vec![("Authorization", wrong.as_str())],
        vec![("Authorization", basic.as_str())],
        vec![("Authorization", right.as_str()), ("Authorization", &wrong)],
    ] {
        let (status, head, body) = tools_list(&server.addr, &headers);
        assert_eq!(status, 401, "{headers:?}: {body}");
        assert!(head.contains("www-authenticate: bearer"), "{head}");
        assert!(!body.contains("get_resource"));
    }
    // No method or path gets around it.
    assert_eq!(send(&server.addr, "GET", &[], "").0, 401);
    assert_eq!(send(&server.addr, "OPTIONS", &[], "").0, 401);
}

#[test]
fn foreign_origins_and_hosts_are_rejected() {
    let server = loopback();
    let auth = bearer();
    for origin in [
        "http://evil.example",
        "http://localhost.evil.example",
        "http://127.0.0.1.evil.example:80",
        "null",
    ] {
        let (status, head, body) = tools_list(
            &server.addr,
            &[("Authorization", &auth), ("Origin", origin)],
        );
        assert_eq!(status, 403, "{origin}: {body}");
        assert!(!head.contains("access-control-allow"), "{head}");
    }
    for origin in [
        "http://localhost:3000",
        "http://127.0.0.1:5173",
        "http://[::1]:8000",
    ] {
        let (status, _, body) = tools_list(
            &server.addr,
            &[("Authorization", &auth), ("Origin", origin)],
        );
        assert_eq!(status, 200, "{origin}: {body}");
    }
    // A rebound DNS name reaches the port but carries its own Host.
    let (status, _, body) = tools_list(
        &server.addr,
        &[("Authorization", &auth), ("Host", "evil.example")],
    );
    assert_eq!(status, 403, "{body}");
}

#[test]
fn non_loopback_needs_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let out = command(dir.path())
        .args(["--http", "0.0.0.0:0"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("--http-allow-remote"), "{stderr}");
    assert!(!stderr.contains("bearer token"), "{stderr}");

    let server = start(&["--http", "0.0.0.0:0", "--http-allow-remote"], true);
    let port = server.addr.rsplit(':').next().unwrap();
    let addr = format!("127.0.0.1:{port}");
    let auth = bearer();
    assert_eq!(tools_list(&addr, &[]).0, 401);
    assert_eq!(tools_list(&addr, &[("Authorization", &auth)]).0, 200);
}

#[test]
fn without_a_file_a_token_is_generated_and_kept_out_of_a_piped_stderr() {
    let mut server = start(&["--http", "127.0.0.1:0"], false);
    let mut line = String::new();
    server.stderr.read_line(&mut line).unwrap();
    let path = line.trim().split_once("written to ").expect(&line).1;
    let token = std::fs::read_to_string(path).unwrap();
    assert_eq!(token.len(), 64);
    assert!(!line.contains(&token), "{line}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let auth = format!("Bearer {token}");
    assert_eq!(tools_list(&server.addr, &[("Authorization", &auth)]).0, 200);
}
