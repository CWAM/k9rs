//! WebSocket `exec`, `attach` and `portforward` endpoints.
//!
//! There are no containers, so the "shell" is an echo: it prints [`PROMPT`],
//! echoes stdin to stdout, and ends on a line `exit` (success) or `exit N`
//! (status `NonZeroExitCode`). A forwarded port echoes every byte back.
//!
//! Frames are `[channel][payload]` as in `v4.channel.k8s.io` / `v5.channel.k8s.io`:
//! exec uses channels 0 (stdin), 1 (stdout), 3 (status) and 4 (resize); port
//! forwarding uses a data and an error channel per port, each opened by a frame
//! carrying the port number (little endian).

use axum::extract::ws::{Message, WebSocket};
use axum::response::Response;
use bytes::Bytes;
use serde_json::json;

/// What the echo shell prints when a session starts.
pub const PROMPT: &str = "fake$ ";

const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STATUS: u8 = 3;

/// Subprotocols offered for exec and attach.
const EXEC_PROTOCOLS: [&str; 2] = ["v5.channel.k8s.io", "v4.channel.k8s.io"];
/// Subprotocols offered for port forwarding.
const PF_PROTOCOLS: [&str; 2] = ["v4.channel.k8s.io", "portforward.k8s.io"];

fn frame(channel: u8, payload: &[u8]) -> Message {
    let mut f = Vec::with_capacity(payload.len() + 1);
    f.push(channel);
    f.extend_from_slice(payload);
    Message::Binary(Bytes::from(f))
}

/// Accept an exec/attach upgrade and run the echo shell on it.
pub fn exec(upgrade: axum::extract::ws::WebSocketUpgrade) -> Response {
    upgrade.protocols(EXEC_PROTOCOLS).on_upgrade(shell)
}

/// Accept a port-forward upgrade for `ports`.
pub fn portforward(upgrade: axum::extract::ws::WebSocketUpgrade, ports: Vec<u16>) -> Response {
    upgrade
        .protocols(PF_PROTOCOLS)
        .on_upgrade(move |ws| echo_ports(ws, ports))
}

fn exit_status(line: &str) -> Option<serde_json::Value> {
    let mut words = line.split_whitespace();
    if words.next() != Some("exit") {
        return None;
    }
    let code: i32 = words.next().and_then(|c| c.parse().ok()).unwrap_or(0);
    Some(if code == 0 {
        json!({"metadata": {}, "status": "Success"})
    } else {
        json!({
            "metadata": {}, "status": "Failure", "reason": "NonZeroExitCode",
            "message": format!("command terminated with non-zero exit code: {code}"),
            "details": {"causes": [{"reason": "ExitCode", "message": code.to_string()}]},
        })
    })
}

async fn shell(mut ws: WebSocket) {
    if ws.send(frame(STDOUT, PROMPT.as_bytes())).await.is_err() {
        return;
    }
    let mut line = Vec::new();
    while let Some(Ok(msg)) = ws.recv().await {
        let Message::Binary(b) = msg else { continue };
        let Some((&STDIN, data)) = b.split_first() else {
            continue;
        };
        for &c in data {
            let newline = c == b'\r' || c == b'\n';
            let echo: &[u8] = if newline {
                b"\r\n"
            } else {
                std::slice::from_ref(&c)
            };
            if ws.send(frame(STDOUT, echo)).await.is_err() {
                return;
            }
            if !newline {
                line.push(c);
                continue;
            }
            if let Some(status) = exit_status(&String::from_utf8_lossy(&line)) {
                let _ = ws.send(frame(STATUS, status.to_string().as_bytes())).await;
                let _ = ws.send(Message::Close(None)).await;
                return;
            }
            line.clear();
            if ws.send(frame(STDOUT, PROMPT.as_bytes())).await.is_err() {
                return;
            }
        }
    }
}

async fn echo_ports(mut ws: WebSocket, ports: Vec<u16>) {
    for (i, port) in ports.iter().enumerate() {
        let Ok(data) = u8::try_from(2 * i) else {
            return;
        };
        for channel in [data, data + 1] {
            if ws.send(frame(channel, &port.to_le_bytes())).await.is_err() {
                return;
            }
        }
    }
    while let Some(Ok(msg)) = ws.recv().await {
        let Message::Binary(b) = msg else { continue };
        // Data channels are even; whatever is written there comes back.
        if b.first().is_some_and(|c| c % 2 == 0) && ws.send(Message::Binary(b)).await.is_err() {
            return;
        }
    }
}
