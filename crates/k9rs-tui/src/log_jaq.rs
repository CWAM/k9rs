//! `jaq` (jq) expressions over JSON log lines (k9s #364).
//!
//! An expression is run on every JSON record; what it yields replaces the line,
//! and a record it yields nothing for is hidden. It runs on the UI thread and
//! cannot be interrupted, so its cost is bounded up front: constructs that loop
//! on their own are rejected, long lines are not evaluated, only a few outputs
//! are taken, and the caller gives up on an expression that is slow anyway.

use std::fmt::Write as _;

use jaq_core::data::JustLut;
use jaq_core::load::lex::{Lexer, StrPart, Tok, Token};
use jaq_core::load::{Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Vars, unwrap_valr};
use jaq_json::Val;

/// Longest accepted expression, in bytes.
pub const MAX_EXPR: usize = 1000;
/// Lines longer than this are not evaluated.
pub const MAX_LINE: usize = 32 * 1024;
/// Outputs taken per line.
const MAX_OUTPUTS: usize = 16;
/// Bytes of output kept per line.
const MAX_OUTPUT: usize = 8 * 1024;
/// Largest number literal accepted next to a `*` (`"x" * n` allocates `n`).
const MAX_FACTOR: f64 = 1e6;

/// Words that can loop without input to bound them, end the process, or read
/// or write outside the line.
const REFUSED: &[&str] = &[
    "combinations",
    "debug",
    "def",
    "env",
    "halt",
    "halt_error",
    "import",
    "include",
    "input",
    "inputs",
    "range",
    "recurse",
    "repeat",
    "stderr",
    "until",
    "while",
];

/// A compiled expression.
pub struct Jaq {
    expr: String,
    filter: jaq_core::Filter<JustLut<Val>>,
}

impl std::fmt::Debug for Jaq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Jaq").field(&self.expr).finish()
    }
}

/// Walk the tokens, refusing what [`REFUSED`] and [`MAX_FACTOR`] rule out.
fn check(tokens: &[Token<&str>], multiplies: &mut bool, large: &mut bool) -> Result<(), String> {
    for (i, Token(text, tok)) in tokens.iter().enumerate() {
        // `{range: .x}` names a key, not the function.
        let is_key = tokens.get(i + 1).is_some_and(|t| t.0 == ":");
        match tok {
            Tok::Word if !is_key && REFUSED.contains(text) => {
                return Err(format!("`{text}` is not allowed in log filters"));
            }
            Tok::Var if *text == "$ENV" => return Err("`$ENV` is not allowed".into()),
            Tok::Sym if matches!(*text, "*" | "*=") => *multiplies = true,
            Tok::Num => *large |= text.parse::<f64>().is_ok_and(|n| n > MAX_FACTOR),
            Tok::Block(inner) => check(inner, multiplies, large)?,
            Tok::Str(parts) => {
                for part in parts {
                    if let StrPart::Term(term) = part {
                        check(std::slice::from_ref(term), multiplies, large)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

impl Jaq {
    /// Compile `expr`.
    ///
    /// # Errors
    /// A message for the user: a syntax error, an unknown name, or a construct
    /// that is not allowed.
    pub fn compile(expr: &str) -> Result<Self, String> {
        if expr.len() > MAX_EXPR {
            return Err(format!("expression is longer than {MAX_EXPR} bytes"));
        }
        let tokens = Lexer::new(expr).lex().map_err(|e| {
            let (expected, at) = e.first().map_or(("token", ""), |(x, at)| (x.as_str(), at));
            format!("expected {expected} at `{}`", excerpt(at))
        })?;
        let (mut multiplies, mut large) = (false, false);
        check(&tokens, &mut multiplies, &mut large)?;
        if multiplies && large {
            return Err(format!(
                "numbers above {MAX_FACTOR} cannot be used with `*`"
            ));
        }

        let defs = jaq_core::defs()
            .chain(jaq_std::defs())
            .chain(jaq_json::defs());
        let funs = jaq_core::funs()
            .chain(jaq_std::funs())
            .chain(jaq_json::funs());
        let loader = Loader::new(defs);
        let arena = Arena::default();
        let file = File {
            code: expr,
            path: (),
        };
        let modules = loader
            .load(&arena, file)
            .map_err(|_| "syntax error".to_owned())?;
        let filter = Compiler::default()
            .with_funs(funs)
            .compile(modules)
            .map_err(|errors| {
                let names: Vec<String> = errors
                    .iter()
                    .flat_map(|(_, e)| e)
                    .map(|(name, kind)| format!("unknown {} `{name}`", kind.as_str()))
                    .collect();
                names.join(", ")
            })?;
        Ok(Self {
            expr: expr.to_owned(),
            filter,
        })
    }

    /// The source text.
    pub fn expr(&self) -> &str {
        &self.expr
    }

    /// The line to show for the JSON record `line`: the outputs, strings raw
    /// and the rest as compact JSON, separated by spaces. `None` when there is
    /// no output. A failure is shown in place of the line.
    pub fn apply(&self, line: &str) -> Option<String> {
        if line.len() > MAX_LINE {
            return Some(format!("jaq: line over {MAX_LINE} bytes not evaluated"));
        }
        let input = match jaq_json::read::parse_single(line.as_bytes()) {
            Ok(v) => v,
            Err(e) => return Some(format!("jaq error: {e}")),
        };
        let ctx = Ctx::<JustLut<Val>>::new(&self.filter.lut, Vars::new([]));
        let outputs = self.filter.id.run((ctx, input)).map(unwrap_valr);
        let mut out: Option<String> = None;
        for result in outputs.take(MAX_OUTPUTS) {
            let out = out.get_or_insert_default();
            if !out.is_empty() {
                out.push(' ');
            }
            match result {
                Ok(Val::TStr(s)) => out.push_str(&String::from_utf8_lossy(&s)),
                Ok(v) => {
                    let _ = write!(out, "{v}");
                }
                Err(e) => {
                    let _ = write!(out, "jaq error: {e}");
                    break;
                }
            }
            if out.len() > MAX_OUTPUT {
                break;
            }
        }
        out.map(one_line)
    }
}

/// Cut to [`MAX_OUTPUT`] and replace control characters, which a log row
/// cannot hold.
fn one_line(mut s: String) -> String {
    if s.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    if s.chars().any(char::is_control) {
        s = s
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
    }
    s
}

fn excerpt(s: &str) -> String {
    s.chars().take(20).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(expr: &str, line: &str) -> Option<String> {
        Jaq::compile(expr).expect("compiles").apply(line)
    }

    #[test]
    fn outputs_replace_the_line_and_no_output_hides_it() {
        let line = r#"{"level":"error","msg":"disk full","n":3}"#;
        assert_eq!(run(".msg", line).as_deref(), Some("disk full"));
        assert_eq!(
            run(r"{l: .level, n: (.n * 2)}", line).as_deref(),
            Some(r#"{"l":"error","n":6}"#)
        );
        assert_eq!(run(".level, .n", line).as_deref(), Some("error 3"));
        assert_eq!(run(r#"select(.level == "info")"#, line), None);
        assert_eq!(run(r#""\(.msg)!""#, line).as_deref(), Some("disk full!"));
        assert_eq!(run(".msg", r#"{"msg":"a\nb"}"#).as_deref(), Some("a b"));
    }

    #[test]
    fn runtime_errors_take_the_place_of_the_line() {
        let out = run(".msg + 1", r#"{"msg":"x"}"#).expect("shown");
        assert!(out.starts_with("jaq error:"), "{out}");
        let long = format!(r#"{{"msg":"{}"}}"#, "x".repeat(MAX_LINE));
        assert!(run(".msg", &long).expect("shown").contains("not evaluated"));
    }

    #[test]
    fn bad_and_unbounded_expressions_are_refused() {
        for (expr, why) in [
            (".a |", "syntax"),
            ("(.a", "expected"),
            ("nope", "unknown filter `nope`"),
            ("[range(1e12)]", "`range`"),
            ("def f: f; f", "`def`"),
            (r#""\(last(repeat(1)))""#, "`repeat`"),
            ("halt", "`halt`"),
            ("$ENV", "$ENV"),
            (r#""x" * 1000000000"#, "cannot be used with"),
        ] {
            let e = Jaq::compile(expr).expect_err(expr);
            assert!(e.contains(why), "{expr}: {e}");
        }
        assert!(Jaq::compile("{range: .x} | .range").is_ok());
        assert!(Jaq::compile(&".".repeat(MAX_EXPR + 1)).is_err());
    }
}
