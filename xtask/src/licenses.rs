//! `cargo xtask licenses`: the notices of everything linked into the release
//! binaries, written to `THIRD-PARTY-LICENSES.md`. The file is committed, so
//! that the release archives and the Docker image can ship it as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::Value;

/// The packages whose binaries are released.
const RELEASED: [&str; 2] = ["k9rs", "k9rs-mcp"];

const FILE: &str = "THIRD-PARTY-LICENSES.md";

/// What no crate's licence file covers: the syntax definitions inside `syntect`.
const EXTRA: &str = "\
## Syntax definitions bundled with syntect

The binaries embed the default syntax definitions that the `syntect` crate
builds from the Sublime Text packages (<https://github.com/sublimehq/Packages>).
That repository's `LICENSE` file
(<https://github.com/sublimehq/Packages/blob/master/LICENSE>), verbatim:

```text
If not otherwise specified (see below), files in this repository fall under the following license:

    Permission to copy, use, modify, sell and distribute this
    software is granted. This software is provided \"as is\" without
    express or implied warranty, and with no claim as to its
    suitability for any purpose.

An exception is made for files in readable text which contain their own license information, or files where an accompanying file exists (in the same directory) with a “-license” suffix added to the base-name name of the original file, and an extension of txt, html, or similar. For example “tidy” is accompanied by “tidy-license.txt”.
```
";

/// One third-party package.
struct Crate {
    /// `name version`.
    id: String,
    license: String,
    authors: String,
    source: String,
    /// Licence and notice files: `(file name, text)`.
    files: Vec<(String, String)>,
}

fn is_notice(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    [
        "LICENSE",
        "LICENCE",
        "COPYING",
        "COPYRIGHT",
        "NOTICE",
        "UNLICENSE",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

fn notices(dir: &Path, declared: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let fail = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let mut paths = BTreeSet::new();
    for entry in std::fs::read_dir(dir).map_err(|e| fail(dir, e))? {
        let path = entry.map_err(|e| fail(dir, e))?.path();
        let notice = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_notice);
        if notice && path.is_file() {
            paths.insert(path);
        }
    }
    paths.extend(declared.map(|f| dir.join(f)).filter(|p| p.is_file()));
    paths
        .iter()
        .map(|p| {
            let bytes = std::fs::read(p).map_err(|e| fail(p, e))?;
            let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
            Ok((name.unwrap_or_default(), text.trim_end().to_owned()))
        })
        .collect()
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// The elements of a JSON array; none for anything else.
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// The ids of the packages linked into (or generating code for) the released
/// binaries: normal and build dependencies, not dev-dependencies.
fn linked(meta: &Value) -> BTreeSet<&str> {
    let nodes: BTreeMap<&str, &Value> = list(&meta["resolve"]["nodes"])
        .iter()
        .map(|n| (text(n, "id"), n))
        .collect();
    let mut todo: Vec<&str> = list(&meta["packages"])
        .iter()
        .filter(|p| p["source"].is_null() && RELEASED.contains(&text(p, "name")))
        .map(|p| text(p, "id"))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        for dep in nodes.get(id).map_or(&[][..], |n| list(&n["deps"])) {
            if list(&dep["dep_kinds"]).iter().any(|k| k["kind"] != "dev") {
                todo.push(text(dep, "pkg"));
            }
        }
    }
    seen
}

fn crates(meta: &Value) -> Result<Vec<Crate>, String> {
    let ids = linked(meta);
    let mut out = Vec::new();
    for p in meta["packages"].as_array().into_iter().flatten() {
        // Workspace packages have no source; they are ours.
        if p["source"].is_null() || !ids.contains(text(p, "id")) {
            continue;
        }
        let dir = PathBuf::from(text(p, "manifest_path"));
        let dir = dir.parent().ok_or("a manifest without a directory")?;
        let authors: Vec<&str> = p["authors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        out.push(Crate {
            id: format!("{} {}", text(p, "name"), text(p, "version")),
            license: match text(p, "license") {
                "" => "see its licence file".to_owned(),
                l => l.to_owned(),
            },
            authors: authors.join(", "),
            source: format!(
                "https://crates.io/crates/{}/{}",
                text(p, "name"),
                text(p, "version")
            ),
            files: notices(dir, p["license_file"].as_str())?,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// A fence longer than any run of backticks in `body`.
fn fence(body: &str) -> String {
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

fn document(crates: &[Crate]) -> String {
    let mut out = String::from(
        "# Third-party licences\n\n\
         k9rs and k9rs-mcp are built from the crates below (every target; build\n\
         dependencies included) and the Rust standard library (MIT OR Apache-2.0).\n\
         The source of each crate, also of the MPL-2.0 ones, is at its link.\n\n\
         Generated by `cargo xtask licenses`; do not edit.\n\n\
         ## Crates\n\n\
         | Crate | Licence | Authors |\n| --- | --- | --- |\n",
    );
    for c in crates {
        let authors = c.authors.replace('|', "/").replace('<', "&lt;");
        let _ = writeln!(
            out,
            "| [{}]({}) | {} | {authors} |",
            c.id, c.source, c.license
        );
    }
    // Texts that differ only in layout are printed once, with everyone who
    // uses them.
    let mut texts: BTreeMap<String, (Vec<String>, &str)> = BTreeMap::new();
    for c in crates {
        for (name, body) in &c.files {
            let words: Vec<&str> = body.split_whitespace().collect();
            let entry = texts
                .entry(words.join(" "))
                .or_insert_with(|| (Vec::new(), body));
            entry.0.push(format!("{} ({name})", c.id));
        }
    }
    let mut texts: Vec<(Vec<String>, &str)> = texts.into_values().collect();
    texts.sort();
    out.push('\n');
    out.push_str(EXTRA);
    let bare: Vec<&str> = crates
        .iter()
        .filter(|c| c.files.is_empty())
        .map(|c| c.id.as_str())
        .collect();
    if !bare.is_empty() {
        let _ = write!(
            out,
            "\n## Crates published without a licence file\n\n\
             These are used under the licence named in the table, by the authors\n\
             named there; the standard texts appear below with other crates:\n\n{}.\n",
            bare.join(", ")
        );
    }
    out.push_str("\n## Licence texts\n");
    for (users, body) in texts {
        let fence = fence(body);
        let _ = write!(
            out,
            "\n### {}\n\n{fence}text\n{body}\n{fence}\n",
            users.join(", ")
        );
    }
    out
}

fn generate(root: &Path) -> Result<String, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let meta: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    Ok(document(&crates(&meta)?))
}

/// Write the file, or with `--check` fail when it is out of date.
pub fn run(args: &[String]) -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let path = root.join(FILE);
    let check = args.iter().any(|a| a == "--check");
    let result = generate(&root).and_then(|text| {
        if !check {
            return std::fs::write(&path, text).map_err(|e| format!("{FILE}: {e}"));
        }
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        if old.replace("\r\n", "\n") == text {
            Ok(())
        } else {
            Err(format!("{FILE} is out of date: run `cargo xtask licenses`"))
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask licenses: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dev_dependencies_are_left_out_and_texts_are_shared() {
        let dep = |id: &str, kind: Value| json!({"pkg": id, "dep_kinds": [{"kind": kind}]});
        let meta = json!({
            "packages": [{"id": "me", "name": "k9rs", "source": null}],
            "resolve": {"nodes": [
                {"id": "me", "deps": [dep("a", Value::Null), dep("b", json!("build")),
                                      dep("c", json!("dev"))]},
            ]},
        });
        assert_eq!(linked(&meta), BTreeSet::from(["me", "a", "b"]));
        let with = |id: &str| Crate {
            id: id.to_owned(),
            license: "MIT".to_owned(),
            authors: String::new(),
            source: String::new(),
            files: vec![("LICENSE".to_owned(), "same ``` text".to_owned())],
        };
        let doc = document(&[with("a 1"), with("b 1")]);
        assert!(doc.contains("### a 1 (LICENSE), b 1 (LICENSE)\n\n````text"));
        assert_eq!(doc.matches("same ``` text").count(), 1);
    }
}
