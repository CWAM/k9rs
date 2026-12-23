//! Problems found in configuration files, with their place, for the startup
//! message and the `:warnings` view.

use k9rs_config::Warning;

/// One problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// File (or other source, such as an environment variable).
    pub file: String,
    /// 1-based line, when known.
    pub line: Option<u32>,
    /// 1-based column, when known.
    pub column: Option<u32>,
    /// What is wrong.
    pub message: String,
    /// Already announced on its own: listed, but not counted by [`flash`].
    pub announced: bool,
}

impl Problem {
    /// A problem without a position.
    pub fn new(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            line: None,
            column: None,
            message: message.into(),
            announced: false,
        }
    }

    /// Take over a loader warning, finding its line and column: parse errors
    /// carry them in the message (`skipped: file:line:col: …`), unknown fields
    /// are looked up in the file.
    pub fn from_warning(w: &Warning) -> Self {
        let mut p = Self {
            file: w.file.clone(),
            line: w.line,
            column: w.column,
            message: w.message.clone(),
            announced: false,
        };
        if p.line.is_none()
            && let Some((line, column, message)) = position_in_summary(&w.file, &w.message)
        {
            (p.line, p.column) = (Some(line), Some(column));
            p.message = format!("skipped: {message}");
        }
        if p.line.is_none()
            && let Some(path) = &w.path
            && let Ok(src) = std::fs::read_to_string(&w.file)
            && let Some((line, column)) = locate(&src, path)
        {
            (p.line, p.column) = (Some(line), Some(column));
        }
        p
    }

    /// The offending line with a caret under the column, in the style of
    /// compiler diagnostics. `None` without a position or a readable file.
    pub fn snippet(&self) -> Option<String> {
        let line = self.line?;
        let column = self.column.unwrap_or(1).max(1);
        let source = std::fs::read_to_string(&self.file).ok()?;
        let at = usize::try_from(line).ok()?.checked_sub(1)?;
        let width = line.to_string().len();
        let mut out = format!(
            "{}\n{:width$}--> {}:{line}:{column}\n{:width$} |\n",
            self.message, "", self.file, ""
        );
        // The line before gives the key its place.
        for (i, text) in source
            .lines()
            .enumerate()
            .take(at + 1)
            .skip(at.saturating_sub(1))
        {
            out.push_str(&format!("{:>width$} | {text}\n", i + 1));
        }
        source.lines().nth(at)?;
        let pad = usize::try_from(column - 1).ok()?;
        out.push_str(&format!("{:width$} | {:pad$}^\n", "", ""));
        Some(out)
    }

    /// `file:line:col: message`.
    pub fn summary(&self) -> String {
        match (self.line, self.column) {
            (Some(l), Some(c)) => format!("{}:{l}:{c}: {}", self.file, self.message),
            _ => format!("{}: {}", self.file, self.message),
        }
    }
}

/// Split `skipped: <file>:<line>:<col>: <message>`.
fn position_in_summary<'a>(file: &str, message: &'a str) -> Option<(u32, u32, &'a str)> {
    let rest = message
        .strip_prefix("skipped: ")?
        .strip_prefix(file)?
        .strip_prefix(':')?;
    let (line, rest) = rest.split_once(':')?;
    let (column, rest) = rest.split_once(':')?;
    Some((line.parse().ok()?, column.parse().ok()?, rest.trim()))
}

/// Line and column of the key at the dotted `path` in block-style YAML.
pub fn locate(src: &str, path: &str) -> Option<(u32, u32)> {
    let mut lines = src.lines().enumerate();
    let mut found = None;
    let mut indent: Option<usize> = None;
    // `?` marks an optional value and digits a list index: neither is a key.
    for key in path
        .split('.')
        .filter(|k| *k != "?" && k.parse::<usize>().is_err())
    {
        let (i, column) = lines.by_ref().find_map(|(i, line)| {
            let text = line.trim_start_matches([' ', '-']);
            let at = line.len() - text.len();
            let name = text.split_once(':')?.0.trim().trim_matches(['"', '\'']);
            (name == key && indent.is_none_or(|n| at > n)).then_some((i, at))
        })?;
        indent = Some(column);
        found = Some((u32::try_from(i + 1).ok()?, u32::try_from(column + 1).ok()?));
    }
    found
}

/// The startup message, `None` when there is nothing to say.
pub fn flash(problems: &[Problem]) -> Option<String> {
    let n = problems.iter().filter(|p| !p.announced).count();
    (n > 0).then(|| {
        let s = if n == 1 { "" } else { "s" };
        format!("{n} config warning{s} — :warnings to view")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_config::K9rsConfig;

    fn load(text: &str) -> Vec<Problem> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.yaml"), text).unwrap();
        K9rsConfig::load_dir(Some(dir.path()))
            .warnings
            .iter()
            .map(Problem::from_warning)
            .collect()
    }

    #[test]
    fn parse_errors_have_line_and_column() {
        let p = load("k9s:\n  logger:\n    tail: abc\n");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].line, Some(3), "{p:?}");
        assert!(p[0].column.is_some());
        assert!(p[0].message.starts_with("skipped: "), "{p:?}");
    }

    #[test]
    fn unknown_fields_are_located() {
        let p = load("k9s:\n  refreshRate: 2\n  ui:\n    nope: true\n");
        assert_eq!((p[0].line, p[0].column), (Some(4), Some(5)), "{p:?}");
        assert!(p[0].summary().contains("config.yaml:4:5: unknown field"));
    }

    #[test]
    fn snippets_point_at_the_column() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(&file, "k9s:\n  ui:\n    nope: true\n").unwrap();
        let mut p = Problem::new(file.display().to_string(), "unknown field");
        assert_eq!(p.snippet(), None);
        (p.line, p.column) = (Some(3), Some(5));
        let text = p.snippet().unwrap();
        assert!(
            text.ends_with("2 |   ui:\n3 |     nope: true\n  |     ^\n"),
            "{text}"
        );
    }

    #[test]
    fn flash_counts() {
        assert_eq!(flash(&[]), None);
        let p = [Problem::new("a", "x"), Problem::new("b", "y")];
        assert_eq!(flash(&p).unwrap(), "2 config warnings — :warnings to view");
        let mut told = Problem::new("plugins.yaml", "z");
        told.announced = true;
        assert_eq!(flash(&[told]), None);
    }
}
