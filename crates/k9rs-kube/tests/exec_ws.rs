//! Exec over a real WebSocket, against an in-process fake API server on localhost.
//!
//! The fake speaks `v4.channel.k8s.io`: frames are `[channel byte][payload]`. It echoes
//! stdin to stdout, answers terminal-size messages on channel 4 by recording them, and ends
//! with a status frame on channel 3 when stdin sends `exit`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use k9rs_kube::exec::{ExecError, ExitStatus, exec_interactive, run_pty_bridge};
use kube::api::TerminalSize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

#[derive(Clone, Default)]
struct Seen {
    uris: Arc<Mutex<Vec<String>>>,
    sizes: Arc<Mutex<Vec<String>>>,
}

async fn fake_server(seen: Seen, exit_json: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let cb = |req: &Request, mut resp: Response| {
                    seen.uris.lock().unwrap().push(req.uri().to_string());
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        "v4.channel.k8s.io".parse().unwrap(),
                    );
                    Ok(resp)
                };
                let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(sock, cb).await else {
                    return;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    let Message::Binary(b) = msg else { continue };
                    match b.first() {
                        Some(0) => {
                            let data = &b[1..];
                            if data == b"exit\n" {
                                let mut f = vec![3u8];
                                f.extend_from_slice(exit_json.as_bytes());
                                let _ = ws.send(Message::binary(f)).await;
                                let _ = ws.close(None).await;
                                return;
                            }
                            let mut f = vec![1u8];
                            f.extend_from_slice(data);
                            let _ = ws.send(Message::binary(f)).await;
                        }
                        Some(4) => seen
                            .sizes
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&b[1..]).into_owned()),
                        _ => {}
                    }
                }
            });
        }
    });
    port
}

fn client(port: u16) -> kube::Client {
    let cfg = kube::Config::new(format!("http://127.0.0.1:{port}").parse().unwrap());
    kube::Client::try_from(cfg).unwrap()
}

#[tokio::test]
async fn exec_echoes_through_the_bridge_and_reports_exit_code() {
    let seen = Seen::default();
    let port = fake_server(
        seen.clone(),
        r#"{"status":"Failure","reason":"NonZeroExitCode","message":"exit 3","details":{"causes":[{"reason":"ExitCode","message":"3"}]}}"#,
    )
    .await;
    let c = client(port);
    let mut session = exec_interactive(
        &c,
        "ns",
        "pod-1",
        "app",
        vec!["sh".into(), "-c".into(), "echo".into()],
        true,
    )
    .await
    .unwrap();

    let (mut user_in, local_in) = tokio::io::duplex(1024);
    let (local_out, mut screen) = tokio::io::duplex(1024);
    let (rtx, rrx) = mpsc::channel(4);
    let bridge = tokio::spawn(async move {
        run_pty_bridge(&mut session, local_in, local_out, rrx)
            .await
            .unwrap();
        session
    });

    rtx.send(TerminalSize {
        width: 120,
        height: 30,
    })
    .await
    .unwrap();
    user_in.write_all(b"ping\n").await.unwrap();
    let mut buf = [0u8; 5];
    tokio::time::timeout(Duration::from_secs(5), screen.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"ping\n");
    user_in.write_all(b"exit\n").await.unwrap();

    let session = tokio::time::timeout(Duration::from_secs(5), bridge)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.join().await, ExitStatus::Code(3));

    let uri = seen.uris.lock().unwrap()[0].clone();
    assert!(
        uri.starts_with("/api/v1/namespaces/ns/pods/pod-1/exec?"),
        "{uri}"
    );
    for want in [
        "container=app",
        "stdin=true",
        "stdout=true",
        "tty=true",
        "command=sh",
    ] {
        assert!(uri.contains(want), "{want} missing from {uri}");
    }
    assert!(!uri.contains("stderr=true"), "tty merges stderr: {uri}");
    assert_eq!(
        seen.sizes.lock().unwrap().as_slice(),
        [r#"{"Width":120,"Height":30}"#]
    );
}

#[tokio::test]
async fn success_status_is_success() {
    let port = fake_server(Seen::default(), r#"{"metadata":{},"status":"Success"}"#).await;
    let mut s = exec_interactive(&client(port), "ns", "p", "", vec!["true".into()], false)
        .await
        .unwrap();
    let mut stdin = s.take_stdin().unwrap();
    stdin.write_all(b"exit\n").await.unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), s.join())
        .await
        .unwrap();
    assert!(status.success(), "{status:?}");
}

#[tokio::test]
async fn upgrade_refused_is_protocol_unsupported() {
    // A plain HTTP server that answers 400 to everything, like a SPDY-only apiserver.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    let err = exec_interactive(&client(port), "ns", "p", "", vec!["sh".into()], true)
        .await
        .unwrap_err();
    assert!(matches!(err, ExecError::ProtocolUnsupported(_)), "{err:?}");
}
