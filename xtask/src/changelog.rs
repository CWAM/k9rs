//! `cargo xtask changelog`: release notes from conventional commits.
//!
//! Reads history through the `git` command line, so it works in SHA-256
//! repositories (git-cliff reads through libgit2, which cannot open them yet).
//! Rules: commits since the last full release tag (`vX.Y.Z`; release
//! candidates such as `v0.1.0-rc.1` do not end a section), merge commits left
//! out, grouped by their conventional-commit type; `chore`, `ci`, `build`,
//! `style` and `wip` commits, and commits without a type, are left out.

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, ExitCode};

/// Section titles in the order they appear, and the commit types they take.
const GROUPS: [(&str, &str); 6] = [
    ("feat", "Features"),
    ("fix", "Bug fixes"),
    ("perf", "Performance"),
    ("docs", "Documentation"),
    ("refactor", "Refactoring"),
    ("test", "Tests"),
];

const HEADER: &str = "# Changelog\n\n";

/// One commit that goes into the notes.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    kind: &'static str,
    scope: Option<String>,
    breaking: bool,
    summary: String,
}

/// Parse `type(scope)!: summary` (the subject) plus the body. `None` for a
/// commit that does not go into the notes.
fn parse(subject: &str, body: &str) -> Option<Entry> {
    let (head, summary) = subject.split_once(": ")?;
    let (head, bang) = match head.strip_suffix('!') {
        Some(h) => (h, true),
        None => (head, false),
    };
    let (kind, scope) = match head.split_once('(') {
        Some((k, rest)) => (k, Some(rest.strip_suffix(')')?.to_owned())),
        None => (head, None),
    };
    let kind = GROUPS.iter().find(|(k, _)| *k == kind)?.0;
    let breaking = bang
        || body
            .lines()
            .any(|l| l.starts_with("BREAKING CHANGE:") || l.starts_with("BREAKING-CHANGE:"));
    Some(Entry {
        kind,
        scope: scope.filter(|s| !s.is_empty()),
        breaking,
        summary: summary.trim().to_owned(),
    })
}

/// The `## …` section for `entries`, oldest first within each group.
fn render(version: &str, date: &str, entries: &[Entry]) -> String {
    let mut out = format!("## {} - {date}\n", version.trim_start_matches('v'));
    for (kind, title) in GROUPS {
        let group: Vec<&Entry> = entries.iter().filter(|e| e.kind == kind).collect();
        if group.is_empty() {
            continue;
        }
        let _ = write!(out, "\n### {title}\n\n");
        for e in group {
            out.push_str("- ");
            if e.breaking {
                out.push_str("**Breaking:** ");
            }
            if let Some(scope) = &e.scope {
                let _ = write!(out, "**{scope}:** ");
            }
            out.push_str(&e.summary);
            out.push('\n');
        }
    }
    out
}

/// `existing` with `section` placed first, under the `# Changelog` header.
fn prepend(existing: &str, section: &str) -> String {
    let rest = existing.strip_prefix(HEADER.trim_end()).unwrap_or(existing);
    let rest = rest.trim_start_matches('\n');
    if rest.is_empty() {
        format!("{HEADER}{section}")
    } else {
        format!("{HEADER}{section}\n{rest}")
    }
}

/// A full release tag: `v` and three dot-separated numbers, nothing else.
fn is_release_tag(tag: &str) -> bool {
    let Some(v) = tag.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("git output is not UTF-8: {e}"))
}

/// The newest full release tag that HEAD contains, if any.
fn last_release() -> Result<Option<String>, String> {
    let tags = git(&[
        "tag",
        "--merged",
        "HEAD",
        "--list",
        "v*",
        "--sort=-v:refname",
    ])?;
    Ok(tags
        .lines()
        .map(str::trim)
        .find(|t| is_release_tag(t))
        .map(str::to_owned))
}

/// The entries of the commits since the last full release, oldest first.
fn entries() -> Result<Vec<Entry>, String> {
    let range = match last_release()? {
        Some(tag) => format!("{tag}..HEAD"),
        None => "HEAD".to_owned(),
    };
    // Record separator before each commit, unit separator between subject and body.
    let log = git(&[
        "log",
        "--reverse",
        "--no-merges",
        "--format=%x1e%s%x1f%b",
        &range,
    ])?;
    Ok(log
        .split('\u{1e}')
        .filter_map(|c| {
            let (subject, body) = c.split_once('\u{1f}')?;
            parse(subject.trim(), body)
        })
        .collect())
}

const USAGE: &str = "usage: cargo xtask changelog --tag vX.Y.Z [--prepend CHANGELOG.md]

Writes the notes of the commits since the last full release tag to stdout,
or with --prepend puts them first in the given file (created if missing).";

pub fn run(args: &[String]) -> ExitCode {
    let mut tag = None;
    let mut file = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--tag" => tag = it.next().cloned(),
            "--prepend" => file = it.next().cloned(),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(tag) = tag.filter(|t| is_release_tag(t)) else {
        eprintln!("{USAGE}\n\n--tag takes a full release tag such as v0.1.0");
        return ExitCode::from(2);
    };
    let result = (|| {
        let date = git(&["log", "-1", "--format=%cs", "HEAD"])?;
        let section = render(&tag, date.trim(), &entries()?);
        match &file {
            None => {
                print!("{section}");
                Ok(())
            }
            Some(path) => {
                let path = Path::new(path);
                let existing = std::fs::read_to_string(path).unwrap_or_default();
                std::fs::write(path, prepend(&existing, &section))
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))
            }
        }
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("changelog: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_parse_by_conventional_type() {
        let cases = [
            ("feat: tabs", Some(("feat", None, false, "tabs"))),
            (
                "fix(kube): relative paths",
                Some(("fix", Some("kube"), false, "relative paths")),
            ),
            (
                "perf!: packed objects",
                Some(("perf", None, true, "packed objects")),
            ),
            (
                "refactor(app)!: view ids",
                Some(("refactor", Some("app"), true, "view ids")),
            ),
            ("chore: bump", None),
            ("ci: matrix", None),
            ("merge: wave8/describe", None),
            ("Add a thing", None),
            ("feat(: broken scope", None),
        ];
        for (subject, want) in cases {
            let got = parse(subject, "");
            let got = got
                .as_ref()
                .map(|e| (e.kind, e.scope.as_deref(), e.breaking, e.summary.as_str()));
            assert_eq!(got, want, "{subject}");
        }
        let body = "details\n\nBREAKING CHANGE: the flag is gone";
        assert!(parse("feat: new flag", body).unwrap().breaking);
    }

    #[test]
    fn sections_group_in_order_and_prepend_under_the_header() {
        let entries = [
            parse("fix: b", "").unwrap(),
            parse("feat(ui)!: a", "").unwrap(),
            parse("feat: c", "").unwrap(),
        ];
        let section = render("v0.1.0", "2026-12-27", &entries);
        assert_eq!(
            section,
            "## 0.1.0 - 2026-12-27\n\n### Features\n\n- **Breaking:** **ui:** a\n- c\n\n\
             ### Bug fixes\n\n- b\n"
        );
        let first = prepend("", &section);
        assert_eq!(first, format!("{HEADER}{section}"));
        let older = "## 0.0.1 - 2026-12-01\n\n### Features\n\n- old\n";
        let second = prepend(&format!("{HEADER}{older}"), &section);
        assert_eq!(second, format!("{HEADER}{section}\n{older}"));
    }

    #[test]
    fn only_full_releases_end_a_section() {
        for (tag, want) in [
            ("v0.1.0", true),
            ("v10.20.30", true),
            ("v0.1.0-rc.1", false),
            ("v0.1", false),
            ("0.1.0", false),
            ("v0.1.x", false),
        ] {
            assert_eq!(is_release_tag(tag), want, "{tag}");
        }
    }
}
