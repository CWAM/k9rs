//! Sets `K9RS_COMMIT` and `K9RS_TARGET` for `k9rs info`.

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/diagnostics.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo::rustc-env=K9RS_TARGET={target}");
    // Only in a checkout of k9rs: a published or vendored copy may sit inside
    // another project's repository.
    let mut commit = None;
    if Path::new("../../.git").exists() {
        commit = git(&["rev-parse", "--short=12", "HEAD"]);
        if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"])
            && Path::new(&log).exists()
        {
            println!("cargo::rerun-if-changed={log}");
        }
    }
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=K9RS_COMMIT={commit}");
}
