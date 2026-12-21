//! Interactive shell in a pod: `cargo run -p k9rs-kube --example exec -- <ns> <pod> [container]`.
//!
//! Shows how the bin wires [`k9rs_kube::exec`]: open the session, bridge stdin/stdout,
//! forward terminal resizes, read the exit status. A real UI must put the local terminal
//! in raw mode first (e.g. crossterm `enable_raw_mode`) and feed `Event::Resize`; this
//! example reads line-buffered stdin and only sends the initial size.

use k9rs_kube::exec::{
    ExecError, ShellCommand, exec_interactive, kubectl_exec_argv, run_pty_bridge,
};
use kube::api::TerminalSize;
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(ns), Some(pod)) = (args.next(), args.next()) else {
        eprintln!("usage: exec <namespace> <pod> [container]");
        return Ok(());
    };
    let container = args.next().unwrap_or_default();
    let client = kube::Client::try_default().await?;
    let cmd = ShellCommand::default_shell().into_argv();

    let mut session =
        match exec_interactive(&client, &ns, &pod, &container, cmd.clone(), true).await {
            Ok(s) => s,
            Err(ExecError::ProtocolUnsupported(why)) => {
                // The bin runs this argv (with the TUI suspended) and tells the user once.
                let legacy = kubectl_exec_argv(None, None, &ns, &pod, &container, &cmd);
                eprintln!(
                    "WebSocket exec unavailable ({why}); fall back to: {}",
                    legacy.join(" ")
                );
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
    let (resize_tx, resize_rx) = mpsc::channel(8);
    let _ = resize_tx
        .send(TerminalSize {
            width: 80,
            height: 24,
        })
        .await;
    run_pty_bridge(
        &mut session,
        tokio::io::stdin(),
        tokio::io::stdout(),
        resize_rx,
    )
    .await?;
    let status = session.join().await;
    eprintln!("session ended: {status:?}");
    Ok(())
}
