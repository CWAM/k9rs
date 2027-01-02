//! `cargo xtask demo`: try k9rs against the in-memory fake API server (no cluster needed).
//!
//! Builds `k9rs` and `k9rs-fakeapi`, starts the fake server, writes
//! `<target>/demo/kubeconfig`, and runs `k9rs --kubeconfig … --no-import` with config, state
//! and cache directories redirected to `<target>/demo/xdg/` so your real configuration is
//! never read or written. The server is stopped when k9rs exits.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use crate::e2e::{run_step, workspace_root};

const USAGE: &str = "usage: cargo xtask demo [--pods N] [--churn] [--release] [-- <k9rs args>]

  --pods N    generate N synthetic pods (namespaces load-0..load-9; press 0 for all namespaces)
  --churn     create/update/delete pods in `default` every ~1.5s so the UI visibly updates
  --release   build and run optimised binaries (use with large --pods)
  -- ARGS     extra arguments passed to k9rs";

/// Parsed command line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Opts {
    /// Synthetic pod count.
    pub pods: usize,
    /// Enable churn.
    pub churn: bool,
    /// Release profile.
    pub release: bool,
    /// Extra arguments for k9rs.
    pub extra: Vec<String>,
}

/// Parse `args` (everything after `demo`).
pub fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--pods" => {
                let v = it.next().ok_or("--pods needs a number")?;
                o.pods = v
                    .parse()
                    .map_err(|_| format!("--pods: `{v}` is not a number"))?;
            }
            "--churn" => o.churn = true,
            "--release" => o.release = true,
            "--" => {
                o.extra = it.by_ref().cloned().collect();
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok(o)
}

/// Where cargo puts binaries: `$CARGO_TARGET_DIR` or `<root>/target`.
pub(crate) fn target_dir(root: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Entry point.
pub fn run(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask demo: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match demo(&o) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xtask demo: {e}");
            ExitCode::FAILURE
        }
    }
}

fn demo(o: &Opts) -> Result<ExitCode, String> {
    let root = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut build = Command::new(&cargo);
    build
        .current_dir(&root)
        .args(["build", "-p", "k9rs", "-p", "k9rs-fakeapi"]);
    if o.release {
        build.arg("--release");
    }
    run_step(&mut build, "cargo build")?;

    let profile = if o.release { "release" } else { "debug" };
    let bin = target_dir(&root).join(profile);
    let exe = std::env::consts::EXE_SUFFIX;
    let (k9rs, fake) = (
        bin.join(format!("k9rs{exe}")),
        bin.join(format!("k9rs-fakeapi{exe}")),
    );
    let demo_dir = target_dir(&root).join("demo");
    let xdg = demo_dir.join("xdg");
    let kubeconfig = demo_dir.join("kubeconfig");
    std::fs::create_dir_all(&xdg).map_err(|e| format!("{}: {e}", xdg.display()))?;
    let _ = std::fs::remove_file(&kubeconfig);

    let mut srv = Command::new(&fake);
    srv.arg("--write-kubeconfig")
        .arg(&kubeconfig)
        .args(["--pods", &o.pods.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if o.churn {
        srv.arg("--churn");
    }
    let mut server = srv
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", fake.display()))?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while !kubeconfig.is_file() {
        if let Ok(Some(status)) = server.try_wait() {
            return Err(format!("fake API server exited early ({status})"));
        }
        if Instant::now() > deadline {
            kill(&mut server);
            return Err("fake API server did not become ready in 30s".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!(
        "fake API ready; kubeconfig: {} (config isolated in {})",
        kubeconfig.display(),
        xdg.display()
    );

    let status = Command::new(&k9rs)
        .arg("--kubeconfig")
        .arg(&kubeconfig)
        .arg("--no-import")
        .args(&o.extra)
        .env("XDG_CONFIG_HOME", xdg.join("config"))
        .env("XDG_STATE_HOME", xdg.join("state"))
        .env("XDG_CACHE_HOME", xdg.join("cache"))
        .env("XDG_DATA_HOME", xdg.join("data"))
        .env_remove("KUBECONFIG")
        .status();
    kill(&mut server);
    match status {
        Ok(s) if s.success() => Ok(ExitCode::SUCCESS),
        Ok(s) => Err(format!("k9rs exited with {s}")),
        Err(e) => Err(format!("cannot run {}: {e}", k9rs.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_flags() {
        let o = parse_args(&a(&[
            "--pods", "500", "--churn", "--", "-A", "-c", "deploy",
        ]))
        .unwrap();
        assert_eq!(o.pods, 500);
        assert!(o.churn && !o.release);
        assert_eq!(o.extra, ["-A", "-c", "deploy"]);
        assert!(parse_args(&a(&["--pods"])).is_err());
        assert!(parse_args(&a(&["--wat"])).is_err());
    }
}
