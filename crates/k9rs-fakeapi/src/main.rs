//! `k9rs-fakeapi`: run the fake API server standalone.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use k9rs_fakeapi::{FakeApi, Options};

/// A fake Kubernetes API server for trying k9rs without a cluster.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    /// Address to listen on (port 0 = pick a free one).
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: SocketAddr,
    /// Write a ready-to-use kubeconfig here.
    #[arg(long, value_name = "PATH")]
    write_kubeconfig: Option<PathBuf>,
    /// Generate N synthetic pods (namespaces load-0..load-9).
    #[arg(long, default_value_t = 0)]
    pods: usize,
    /// Periodically create, update and delete pods in `default`.
    #[arg(long)]
    churn: bool,
    /// Recreate deleted pods of a `ReplicaSet`.
    #[arg(long)]
    controllers: bool,
    /// Churn interval in milliseconds.
    #[arg(long, default_value_t = 1500)]
    churn_interval_ms: u64,
    /// Refuse (and report as not allowed) these, comma separated:
    /// `verb[:resource[:namespace]]`, `*` = any, namespace `@cluster` =
    /// cluster-wide requests only; `discover:<group>` breaks a group's discovery.
    #[arg(long, value_delimiter = ',')]
    deny: Vec<String>,
    /// Extra YAML fixture files to load.
    #[arg(long = "fixture", value_name = "FILE")]
    fixtures: Vec<PathBuf>,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let mut extra = vec![];
    for f in &args.fixtures {
        extra.push(std::fs::read_to_string(f)?);
    }
    let opts = Options {
        bind: args.bind,
        pods: args.pods,
        churn: args
            .churn
            .then(|| Duration::from_millis(args.churn_interval_ms)),
        controllers: args.controllers,
        deny: args.deny,
        extra_fixtures: extra,
        ..Options::default()
    };
    let (addr, api) = FakeApi::start(opts).await?;
    if let Some(path) = &args.write_kubeconfig {
        api.write_kubeconfig(path)?;
        println!("kubeconfig: {}", path.display());
    }
    println!("listening: http://{addr}");
    tokio::signal::ctrl_c().await?;
    drop(api);
    Ok(())
}
