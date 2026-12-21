//! Port-forward: `cargo run -p k9rs-kube --example pf -- svc|pod <ns> <name> <remote-port> [local-port]`.
//!
//! Shows [`k9rs_kube::PortForwardManager`]: start a forward, watch its events, list it,
//! persist it. Ctrl-C stops it.

use k9rs_kube::{ForwardTarget, PortForwardManager, PortForwardSpec};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 4 {
        eprintln!("usage: pf svc|pod <namespace> <name> <remote-port> [local-port]");
        return Ok(());
    }
    let (ns, name) = (a[1].clone(), a[2].clone());
    let target = if a[0] == "pod" {
        ForwardTarget::Pod { ns, name }
    } else {
        ForwardTarget::Service { ns, name }
    };
    let mut spec = PortForwardSpec::new(target, a[3].parse()?);
    spec.local_port = a.get(4).map_or(Ok(0), |p| p.parse())?;

    let manager = PortForwardManager::new(kube::Client::try_default().await?);
    let mut events = manager.subscribe();
    let id = manager.start(spec).await?;
    for info in manager.list() {
        println!(
            "{} {} -> {:?} on {:?}",
            info.id, info.spec.target, info.pod, info.local_addrs
        );
    }
    // The bin saves this list into state.yaml and calls `manager.restore(..)` at startup.
    println!("{}", serde_json::to_string(&manager.save())?);
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => println!("event: {ev:?}"),
                Err(_) => break,
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    manager.stop(id);
    Ok(())
}
