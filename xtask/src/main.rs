//! Developer tasks: `cargo xtask <ci|schema>`.

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("ci") => ci(),
        Some("schema") => schema(),
        _ => {
            eprintln!(
                "usage: cargo xtask <ci|schema>\n\n  ci      fmt --check, clippy -D warnings, test\n  schema  write JSON schemas to schema/"
            );
            ExitCode::from(2)
        }
    }
}

/// Run the same checks CI runs, stopping at the first failure.
fn ci() -> ExitCode {
    let steps: [(&str, &[&str]); 3] = [
        ("fmt", &["fmt", "--all", "--check"]),
        (
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("test", &["test", "--workspace"]),
    ];
    for (name, args) in steps {
        eprintln!("==> cargo {}", args.join(" "));
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(args)
            .status();
        match status {
            Ok(s) if s.success() => {}
            Ok(_) => {
                eprintln!("xtask ci: step `{name}` failed");
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("xtask ci: cannot run cargo: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!("xtask ci: all checks passed");
    ExitCode::SUCCESS
}

/// Write the JSON Schemas of the config formats to `schema/` at the workspace root.
fn schema() -> ExitCode {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../schema");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("xtask schema: cannot create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    for (name, schema) in k9rs_config::all_schemas() {
        let path = dir.join(name);
        let text = match serde_json::to_string_pretty(schema.as_value()) {
            Ok(t) => t + "\n",
            Err(e) => {
                eprintln!("xtask schema: {name}: {e}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("xtask schema: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        eprintln!("wrote schema/{name}");
    }
    ExitCode::SUCCESS
}
