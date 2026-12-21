//! Turning a plugin into an argv-level [`CommandSpec`]. No shell is ever involved:
//! `command` is the program, `args` are expanded one by one, and `pipes` are
//! split with shell-word rules but never expanded (as in k9s).

use crate::set::PluginEntry;
use crate::vars::Vars;

/// A process to start, as argv. Nothing here is interpreted by a shell.
///
/// The bools mirror the flags of the k9s plugin model one-to-one.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandSpec {
    /// Executable, exactly as written in `command:`.
    pub program: String,
    /// Arguments, each one already expanded.
    pub args: Vec<String>,
    /// Extra environment for the child. k9s adds none, so this is empty.
    pub env: Vec<(String, String)>,
    /// Run without suspending the TUI.
    pub background: bool,
    /// Replace the screen with the output when it finishes.
    pub overwrite_output: bool,
    /// Later stages; each stage's stdout feeds the next stage's stdin.
    pub pipes: Vec<CommandSpec>,
    /// The user must confirm before this runs.
    pub needs_confirm: bool,
    /// The plugin is marked dangerous.
    pub dangerous: bool,
}

impl CommandSpec {
    /// A pipe stage: program and arguments only.
    pub fn stage(program: String, args: Vec<String>) -> Self {
        Self {
            program,
            args,
            ..Self::default()
        }
    }
}

/// Why a `pipes:` entry was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PipeError {
    /// Quotes or escapes do not balance.
    #[error("malformed pipe {0:?}")]
    Malformed(String),
    /// The pipe has no program or no arguments; k9s silently skips these.
    #[error("pipe {0:?} needs a program and at least one argument")]
    TooShort(String),
}

/// Split a pipe string into words using POSIX-shell quoting rules,
/// without any expansion.
///
/// # Errors
///
/// Returns `None` when a quote or trailing backslash is unterminated.
pub fn split_words(src: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.peek().copied() {
                            Some(n @ ('"' | '\\' | '$' | '`')) => {
                                cur.push(n);
                                chars.next();
                            }
                            _ => cur.push('\\'),
                        },
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next()?);
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Some(out)
}

/// Parse one `pipes:` entry into an unexpanded stage.
///
/// # Errors
///
/// See [`PipeError`].
pub fn parse_pipe(src: &str) -> Result<CommandSpec, PipeError> {
    let mut words = split_words(src).ok_or_else(|| PipeError::Malformed(src.to_owned()))?;
    if words.len() < 2 {
        return Err(PipeError::TooShort(src.to_owned()));
    }
    let program = words.remove(0);
    Ok(CommandSpec::stage(program, words))
}

/// Build the process for `entry` with `vars` already holding the selection and inputs.
pub fn build_command(entry: &PluginEntry, vars: &Vars) -> CommandSpec {
    let plugin = &entry.plugin;
    CommandSpec {
        program: plugin.command.clone(),
        args: plugin.args.iter().map(|a| vars.expand(&a.0)).collect(),
        env: Vec::new(),
        background: plugin.background,
        overwrite_output: plugin.overwrite_output,
        pipes: entry.pipes.clone(),
        needs_confirm: plugin.should_confirm(),
        dangerous: plugin.dangerous,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_shell_words_without_expanding() {
        assert_eq!(
            split_words("grep -v 'a b' \"c \\\"d\" $HOME").unwrap(),
            vec!["grep", "-v", "a b", "c \"d", "$HOME"]
        );
        assert_eq!(split_words("a\\ b").unwrap(), vec!["a b"]);
        assert_eq!(split_words("''").unwrap(), vec![""]);
        assert!(split_words("echo 'open").is_none());
        assert!(split_words("echo \\").is_none());
        assert_eq!(split_words("   ").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn metacharacters_stay_single_literal_words() {
        let words = split_words("jq . ; rm -rf / | `id` $(whoami)").unwrap();
        // Only whitespace separates words; the shell operators are plain arguments.
        assert_eq!(
            words,
            vec!["jq", ".", ";", "rm", "-rf", "/", "|", "`id`", "$(whoami)"]
        );
    }

    #[test]
    fn pipes_need_a_program_and_an_argument() {
        let p = parse_pipe("jq -r '.items[]'").unwrap();
        assert_eq!(p.program, "jq");
        assert_eq!(p.args, vec!["-r", ".items[]"]);
        assert!(p.pipes.is_empty());
        assert!(matches!(parse_pipe("less"), Err(PipeError::TooShort(_))));
        assert!(matches!(parse_pipe("jq 'x"), Err(PipeError::Malformed(_))));
    }
}
