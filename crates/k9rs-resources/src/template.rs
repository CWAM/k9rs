//! The part of Go's `text/template` that k9s `jumps.yaml` rules use. k9s adds
//! no functions of its own there, so these are Go's built-in ones.
//!
//! * values: `.`, `.a.b`, `$`, `$.a.b`, `"text"`, `` `raw` ``, numbers,
//!   `true`, `false`, `nil`, `( … )`, and `.field` after `)`
//! * pipelines: `a | f x` passes `a` to `f` as its last argument
//! * functions: `index`, `len`, `slice`, `print`, `println`, `printf` (verbs
//!   `%s %v %d %q %%`), `urlquery`, `eq ne lt le gt ge`, `and or not`
//! * blocks: `if` / `else if` / `else`, `with`, `range` (over lists and maps),
//!   `end`; `{{/* comments */}}`; `{{-` and `-}}` trimming
//!
//! Variables, `define`/`template`/`block`, `break`, `continue`, `call`,
//! `html` and `js` are not supported. Unlike Go, writing a value the object
//! does not have is an error rather than `<no value>`.

use std::fmt::Write as _;

use serde_json::Value;

/// Longest rendering; a `range` in a `range` grows fast.
const MAX_OUTPUT: usize = 64 * 1024;
/// Deepest nesting of blocks or parentheses.
const MAX_DEPTH: usize = 32;

/// A parsed template.
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    /// Write the value; the source is for messages.
    Output(Pipeline, String),
    Block {
        kind: Block,
        cond: Pipeline,
        body: Vec<Node>,
        otherwise: Vec<Node>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Block {
    If,
    With,
    Range,
}

/// Commands joined by `|`.
type Pipeline = Vec<Command>;

#[derive(Debug, Clone, PartialEq)]
enum Command {
    Value(Term),
    Call(Function, Vec<Term>),
}

#[derive(Debug, Clone, PartialEq)]
enum Term {
    Dot(Vec<String>),
    Root(Vec<String>),
    Literal(Value),
    Sub(Box<Pipeline>, Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Function {
    Index,
    Len,
    Slice,
    Print,
    Println,
    Printf,
    Urlquery,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
}

const FUNCTIONS: &[(&str, Function)] = &[
    ("index", Function::Index),
    ("len", Function::Len),
    ("slice", Function::Slice),
    ("print", Function::Print),
    ("println", Function::Println),
    ("printf", Function::Printf),
    ("urlquery", Function::Urlquery),
    ("eq", Function::Eq),
    ("ne", Function::Ne),
    ("lt", Function::Lt),
    ("le", Function::Le),
    ("gt", Function::Gt),
    ("ge", Function::Ge),
    ("and", Function::And),
    ("or", Function::Or),
    ("not", Function::Not),
];

impl Template {
    /// Parse `source`.
    ///
    /// # Errors
    /// Syntax errors, unknown functions and unsupported actions.
    pub fn parse(source: &str) -> Result<Self, String> {
        let mut parser = Parser {
            pieces: split(source)?.into_iter(),
            depth: 0,
        };
        let (nodes, end) = parser.nodes()?;
        match end {
            None => Ok(Self { nodes }),
            Some(word) => Err(format!("unexpected {{{{{word}}}}}")),
        }
    }

    /// Fill the template in from `data`.
    ///
    /// # Errors
    /// A value that is written but missing from `data`, a function applied to
    /// the wrong kind of value, or too long a result.
    pub fn render(&self, data: &Value) -> Result<String, String> {
        let mut out = String::new();
        render(&self.nodes, data, data, &mut out)?;
        Ok(out)
    }
}

// ---- parsing -------------------------------------------------------------

enum Piece {
    Text(String),
    Action(String),
}

/// The end of the action that starts `s`: the first `}}` outside quotes and
/// comments.
fn close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(b'*') if c == b'*' && bytes.get(i + 1) == Some(&b'/') => {
                quote = None;
                i += 1;
            }
            Some(q) if c == b'\\' && q != b'`' && q != b'*' => i += 1,
            Some(q) if c == q && q != b'*' => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'`' || c == b'\'' => quote = Some(c),
            None if c == b'/' && bytes.get(i + 1) == Some(&b'*') => {
                quote = Some(b'*');
                i += 1;
            }
            None if c == b'}' && bytes.get(i + 1) == Some(&b'}') => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn split(source: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut rest = source;
    let mut trim_start = false;
    loop {
        let (mut text, after) = match rest.find("{{") {
            Some(i) => (&rest[..i], Some(&rest[i + 2..])),
            None => (rest, None),
        };
        if trim_start {
            text = text.trim_start();
        }
        let Some(mut after) = after else {
            pieces.push(Piece::Text(text.to_owned()));
            return Ok(pieces);
        };
        // `{{-3}}` is a number; trimming needs a space after the dash.
        if let Some(a) = after
            .strip_prefix('-')
            .filter(|a| a.starts_with(char::is_whitespace))
        {
            after = a;
            text = text.trim_end();
        }
        pieces.push(Piece::Text(text.to_owned()));
        let end = close(after).ok_or_else(|| format!("unclosed {{{{ in {source:?}"))?;
        let mut action = &after[..end];
        trim_start = false;
        if let Some(a) = action
            .strip_suffix('-')
            .filter(|a| a.ends_with(char::is_whitespace))
        {
            action = a;
            trim_start = true;
        }
        pieces.push(Piece::Action(action.trim().to_owned()));
        rest = &after[end + 2..];
    }
}

struct Parser {
    pieces: std::vec::IntoIter<Piece>,
    depth: usize,
}

impl Parser {
    /// Nodes up to the end of input, or to an `end` or `else …`, which is
    /// returned.
    fn nodes(&mut self) -> Result<(Vec<Node>, Option<String>), String> {
        let mut nodes = Vec::new();
        while let Some(piece) = self.pieces.next() {
            let action = match piece {
                Piece::Text(t) => {
                    if !t.is_empty() {
                        nodes.push(Node::Text(t));
                    }
                    continue;
                }
                Piece::Action(a) => a,
            };
            if action.starts_with("/*") && action.ends_with("*/") {
                continue;
            }
            let (word, rest) = action
                .split_once(char::is_whitespace)
                .unwrap_or((&action, ""));
            let block = match word {
                "end" | "else" => return Ok((nodes, Some(action))),
                "if" => Some(Block::If),
                "with" => Some(Block::With),
                "range" => Some(Block::Range),
                "define" | "template" | "block" | "break" | "continue" => {
                    return Err(format!("`{word}` is not supported"));
                }
                _ => None,
            };
            nodes.push(match block {
                Some(kind) => self.block(kind, rest)?,
                None => Node::Output(pipeline(&action)?, action.clone()),
            });
        }
        Ok((nodes, None))
    }

    fn block(&mut self, kind: Block, cond: &str) -> Result<Node, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("blocks nested too deeply".into());
        }
        let cond = pipeline(cond)?;
        let (body, end) = self.nodes()?;
        let missing = || "missing {{end}}".to_owned();
        let end = end.ok_or_else(missing)?;
        let otherwise = match end.strip_prefix("else").map(str::trim) {
            None => Vec::new(),
            Some("") => {
                let (nodes, end) = self.nodes()?;
                if end.as_deref() != Some("end") {
                    return Err(missing());
                }
                nodes
            }
            // `else if …` shares the one `end`.
            Some(chained) => match chained.split_once(char::is_whitespace) {
                Some(("if", cond)) => vec![self.block(Block::If, cond)?],
                _ => return Err(format!("`else {chained}` is not supported")),
            },
        };
        self.depth -= 1;
        Ok(Node::Block {
            kind,
            cond,
            body,
            otherwise,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Pipe,
    Open,
    /// `)` and the `.field`s right behind it.
    Close(Vec<String>),
    Literal(Value),
    Path {
        root: bool,
        path: Vec<String>,
    },
    Word(String),
}

fn fields(s: &str) -> Vec<String> {
    s.split('.')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

fn word_len(s: &str) -> usize {
    s.find(|c: char| c.is_whitespace() || matches!(c, '|' | '(' | ')' | '"' | '`'))
        .unwrap_or(s.len())
}

/// A quoted string at the start of `s` and how many bytes it takes.
fn string(s: &str) -> Result<(String, usize), String> {
    let unclosed = || format!("unclosed string in {s:?}");
    let mut chars = s.char_indices();
    let (_, quote) = chars.next().ok_or_else(unclosed)?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Ok((out, i + 1));
        }
        if c == '\\' && quote == '"' {
            let (_, e) = chars.next().ok_or_else(unclosed)?;
            out.push(match e {
                'n' => '\n',
                't' => '\t',
                '"' | '\\' => e,
                _ => return Err(format!("unsupported escape \\{e}")),
            });
        } else {
            out.push(c);
        }
    }
    Err(unclosed())
}

fn tokens(source: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut rest = source.trim_start();
    while let Some(c) = rest.chars().next() {
        let used = match c {
            '|' => {
                out.push(Token::Pipe);
                1
            }
            '(' => {
                out.push(Token::Open);
                1
            }
            ')' => {
                let tail = &rest[1..];
                let len = if tail.starts_with('.') {
                    word_len(tail)
                } else {
                    0
                };
                out.push(Token::Close(fields(&tail[..len])));
                1 + len
            }
            '"' | '`' => {
                let (text, used) = string(rest)?;
                out.push(Token::Literal(Value::String(text)));
                used
            }
            _ => {
                let len = word_len(rest);
                let word = &rest[..len];
                out.push(token(word)?);
                len
            }
        };
        rest = rest[used..].trim_start();
    }
    Ok(out)
}

fn token(word: &str) -> Result<Token, String> {
    if word.starts_with('.') {
        return Ok(Token::Path {
            root: false,
            path: fields(word),
        });
    }
    if let Some(path) = word.strip_prefix('$') {
        return if path.is_empty() || path.starts_with('.') {
            Ok(Token::Path {
                root: true,
                path: fields(path),
            })
        } else {
            Err("variables are not supported".into())
        };
    }
    match word {
        "true" => Ok(Token::Literal(Value::Bool(true))),
        "false" => Ok(Token::Literal(Value::Bool(false))),
        "nil" => Ok(Token::Literal(Value::Null)),
        ":=" | "=" => Err("variables are not supported".into()),
        _ if word.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') => {
            serde_json::from_str::<serde_json::Number>(word.trim_start_matches('+'))
                .map(|n| Token::Literal(Value::Number(n)))
                .map_err(|_| format!("invalid number {word:?}"))
        }
        _ => Ok(Token::Word(word.to_owned())),
    }
}

fn pipeline(source: &str) -> Result<Pipeline, String> {
    let mut tokens = tokens(source)?.into_iter();
    let (pipeline, close) = read_pipeline(&mut tokens, 0)?;
    match close {
        None => Ok(pipeline),
        Some(_) => Err(format!("unexpected `)` in {source:?}")),
    }
}

/// Commands up to the end of the tokens or a `)`, whose fields are returned.
fn read_pipeline(
    tokens: &mut std::vec::IntoIter<Token>,
    depth: usize,
) -> Result<(Pipeline, Option<Vec<String>>), String> {
    if depth > MAX_DEPTH {
        return Err("parentheses nested too deeply".into());
    }
    let mut pipeline = Vec::new();
    let mut function = None;
    let mut terms = Vec::new();
    loop {
        let token = tokens.next();
        match token {
            None | Some(Token::Pipe | Token::Close(_)) => {
                let piped = !pipeline.is_empty();
                pipeline.push(command(function.take(), std::mem::take(&mut terms), piped)?);
                match token {
                    Some(Token::Pipe) => {}
                    Some(Token::Close(path)) => return Ok((pipeline, Some(path))),
                    _ => return Ok((pipeline, None)),
                }
            }
            Some(Token::Word(word)) => {
                let f = FUNCTIONS
                    .iter()
                    .find(|(name, _)| *name == word)
                    .ok_or_else(|| format!("unknown function {word:?}"))?
                    .1;
                if function.is_some() || !terms.is_empty() {
                    return Err(format!("put ( ) around the call of {word:?}"));
                }
                function = Some(f);
            }
            Some(Token::Open) => {
                let (inner, close) = read_pipeline(tokens, depth + 1)?;
                let path = close.ok_or("missing `)`")?;
                terms.push(Term::Sub(Box::new(inner), path));
            }
            Some(Token::Literal(v)) => terms.push(Term::Literal(v)),
            Some(Token::Path { root: true, path }) => terms.push(Term::Root(path)),
            Some(Token::Path { root: false, path }) => terms.push(Term::Dot(path)),
        }
    }
}

fn command(
    function: Option<Function>,
    mut terms: Vec<Term>,
    piped: bool,
) -> Result<Command, String> {
    if let Some(f) = function {
        let given = terms.len() + usize::from(piped);
        let (least, most) = match f {
            Function::Len | Function::Not | Function::Urlquery => (1, 1),
            Function::Ne | Function::Lt | Function::Le | Function::Gt | Function::Ge => (2, 2),
            Function::Eq => (2, usize::MAX),
            Function::Slice => (1, 3),
            Function::Print | Function::Println => (0, usize::MAX),
            Function::Index | Function::Printf | Function::And | Function::Or => (1, usize::MAX),
        };
        if given < least || given > most {
            let name = FUNCTIONS.iter().find(|(_, x)| *x == f).map_or("", |x| x.0);
            return Err(format!("wrong number of arguments for {name}"));
        }
        return Ok(Command::Call(f, terms));
    }
    match (terms.pop(), terms.is_empty(), piped) {
        (Some(term), true, false) => Ok(Command::Value(term)),
        (None, _, _) => Err("empty expression".into()),
        _ => Err("only a function takes arguments".into()),
    }
}

// ---- evaluation ----------------------------------------------------------

struct Scope<'a> {
    dot: &'a Value,
    root: &'a Value,
}

/// The value at `path`; null when there is none.
fn follow(mut at: &Value, path: &[String]) -> Value {
    for part in path {
        match at.get(part) {
            Some(v) => at = v,
            None => return Value::Null,
        }
    }
    at.clone()
}

fn term(t: &Term, scope: &Scope<'_>) -> Result<Value, String> {
    Ok(match t {
        Term::Dot(path) => follow(scope.dot, path),
        Term::Root(path) => follow(scope.root, path),
        Term::Literal(v) => v.clone(),
        Term::Sub(pipeline, path) => follow(&eval(pipeline, scope)?, path),
    })
}

fn eval(pipeline: &Pipeline, scope: &Scope<'_>) -> Result<Value, String> {
    let mut piped = None;
    for command in pipeline {
        piped = Some(match command {
            Command::Value(t) => term(t, scope)?,
            Command::Call(f, args) => call(*f, args, piped.take(), scope)?,
        });
    }
    Ok(piped.unwrap_or_default())
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A value as it is written.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "<no value>".to_owned(),
        other => other.to_string(),
    }
}

fn order(a: &Value, b: &Value) -> Result<std::cmp::Ordering, String> {
    match (a, b) {
        (Value::String(a), Value::String(b)) => Ok(a.cmp(b)),
        (Value::Number(a), Value::Number(b)) => a
            .as_f64()
            .zip(b.as_f64())
            .and_then(|(a, b)| a.partial_cmp(&b))
            .ok_or_else(|| "cannot compare these numbers".to_owned()),
        _ => Err(format!("cannot compare {a} with {b}")),
    }
}

fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => a == b,
    }
}

fn index(v: &Value, key: &Value) -> Value {
    let found = match (v, key) {
        (Value::Array(a), Value::Number(n)) => n
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| a.get(i)),
        (Value::Object(o), Value::String(k)) => o.get(k),
        _ => None,
    };
    found.cloned().unwrap_or_default()
}

fn slice(args: &[Value]) -> Result<Value, String> {
    let at = |i: usize, default: usize| match args.get(i) {
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("slice: {v} is not a position")),
        None => Ok(default),
    };
    let whole = &args[0];
    let outside = || format!("slice: out of range for {whole}");
    match whole {
        Value::String(s) => {
            let (from, to) = (at(1, 0)?, at(2, s.len())?);
            let part = s.get(from..to).ok_or_else(outside)?;
            Ok(Value::String(part.to_owned()))
        }
        Value::Array(a) => {
            let (from, to) = (at(1, 0)?, at(2, a.len())?);
            let part = a.get(from..to).ok_or_else(outside)?;
            Ok(Value::Array(part.to_vec()))
        }
        _ => Err(outside()),
    }
}

fn printf(format: &str, mut args: std::slice::Iter<'_, Value>) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let verb = chars.next();
        if verb == Some('%') {
            out.push('%');
            continue;
        }
        let arg = args.next().ok_or("printf: too few arguments")?;
        match verb {
            Some('s' | 'v' | 'd') => out.push_str(&text(arg)),
            Some('q') => {
                let _ = write!(out, "{}", Value::String(text(arg)));
            }
            _ => return Err(format!("printf: unsupported verb in {format:?}")),
        }
    }
    Ok(out)
}

fn call(
    f: Function,
    args: &[Term],
    piped: Option<Value>,
    scope: &Scope<'_>,
) -> Result<Value, String> {
    // `and` and `or` stop at the argument that decides.
    if matches!(f, Function::And | Function::Or) {
        let mut last = Value::Null;
        let values = args.iter().map(|a| term(a, scope));
        for value in values.chain(piped.map(Ok)) {
            last = value?;
            if truthy(&last) == (f == Function::Or) {
                break;
            }
        }
        return Ok(last);
    }
    let mut values = args
        .iter()
        .map(|a| term(a, scope))
        .collect::<Result<Vec<_>, _>>()?;
    values.extend(piped);
    // `command` checked the number of arguments.
    let first = values.first().cloned().unwrap_or_default();
    let second = || values.get(1).cloned().unwrap_or_default();
    Ok(match f {
        Function::Index => values[1..].iter().fold(first, |v, key| index(&v, key)),
        Function::Len => match &first {
            Value::String(s) => s.len().into(),
            Value::Array(a) => a.len().into(),
            Value::Object(o) => o.len().into(),
            other => return Err(format!("len: {other} has no length")),
        },
        Function::Slice => slice(&values)?,
        Function::Print => {
            let mut out = String::new();
            for (i, v) in values.iter().enumerate() {
                if i > 0 && !v.is_string() && !values[i - 1].is_string() {
                    out.push(' ');
                }
                out.push_str(&text(v));
            }
            out.into()
        }
        Function::Println => {
            let words: Vec<String> = values.iter().map(text).collect();
            format!("{}\n", words.join(" ")).into()
        }
        Function::Printf => {
            let format = first.as_str().ok_or("printf: the format is not a string")?;
            printf(format, values[1..].iter())?.into()
        }
        Function::Urlquery => {
            let mut out = String::new();
            for b in text(&first).bytes() {
                match b {
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        out.push(char::from(b));
                    }
                    b' ' => out.push('+'),
                    _ => {
                        let _ = write!(out, "%{b:02X}");
                    }
                }
            }
            out.into()
        }
        Function::Eq => values[1..].iter().any(|v| equal(&first, v)).into(),
        Function::Ne => (!equal(&first, &second())).into(),
        Function::Lt => order(&first, &second())?.is_lt().into(),
        Function::Le => order(&first, &second())?.is_le().into(),
        Function::Gt => order(&first, &second())?.is_gt().into(),
        Function::Ge => order(&first, &second())?.is_ge().into(),
        Function::Not => (!truthy(&first)).into(),
        Function::And | Function::Or => Value::Null,
    })
}

fn render(nodes: &[Node], dot: &Value, root: &Value, out: &mut String) -> Result<(), String> {
    for node in nodes {
        let scope = Scope { dot, root };
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Output(pipeline, source) => match eval(pipeline, &scope)? {
                Value::Null | Value::Array(_) | Value::Object(_) => {
                    return Err(format!("the object has no value for {source}"));
                }
                value => out.push_str(&text(&value)),
            },
            Node::Block {
                kind,
                cond,
                body,
                otherwise,
            } => {
                let value = eval(cond, &scope)?;
                match kind {
                    _ if !truthy(&value) => render(otherwise, dot, root, out)?,
                    Block::If => render(body, dot, root, out)?,
                    Block::With => render(body, &value, root, out)?,
                    Block::Range => {
                        let items: Vec<&Value> = match &value {
                            Value::Array(a) => a.iter().collect(),
                            Value::Object(o) => {
                                let mut entries: Vec<_> = o.iter().collect();
                                entries.sort_by_key(|(k, _)| *k);
                                entries.into_iter().map(|(_, v)| v).collect()
                            }
                            other => return Err(format!("range: cannot go over {other}")),
                        };
                        for item in items {
                            render(body, item, root, out)?;
                        }
                    }
                }
            }
        }
        if out.len() > MAX_OUTPUT {
            return Err("the result is too long".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data() -> Value {
        json!({
            "metadata": {"name": "web", "namespace": "shop", "labels": {"app.io/name": "w"}},
            "spec": {"replicas": 2, "paused": false, "volumeName": "pv-1",
                     "ports": [{"name": "a", "port": 80}, {"name": "b", "port": 81}],
                     "selector": {"b": "2", "a": "1"}}
        })
    }

    fn run(source: &str) -> Result<String, String> {
        Template::parse(source)?.render(&data())
    }

    #[test]
    fn values_functions_and_pipelines() {
        for (source, want) in [
            ("metadata.name={{.metadata.name}}", "metadata.name=web"),
            (r#"{{ index .metadata.labels "app.io/name" }}"#, "w"),
            ("{{ index .spec.ports 1 \"name\" }}", "b"),
            ("{{ (index .spec.ports 0).port }}", "80"),
            ("{{ $.metadata.namespace }}", "shop"),
            ("{{ .metadata.name | printf \"%s-%s\" \"x\" }}", "x-web"),
            (
                r#"{{printf "%q %d%%" .metadata.name .spec.replicas}}"#,
                "\"web\" 2%",
            ),
            ("{{ len .spec.ports }}", "2"),
            ("{{ slice .metadata.name 0 2 }}", "we"),
            ("{{ print .metadata.name \"-\" .spec.replicas }}", "web-2"),
            ("{{ urlquery \"a b/c\" }}", "a+b%2Fc"),
            ("{{ or .spec.nope .metadata.name }}", "web"),
            ("{{ and .spec.replicas .metadata.name }}", "web"),
            ("{{ not .spec.paused }}", "true"),
            (
                "{{ eq .spec.replicas 1 2 }} {{ ne .spec.replicas 2 }}",
                "true false",
            ),
            (
                "{{ lt .spec.replicas 3 }} {{ ge \"b\" \"c\" }}",
                "true false",
            ),
            ("a  {{- \" b \" -}}  c", "a b c"),
            ("{{/* }} */}}x", "x"),
            ("{{ \"}}\" }}{{ `\\n` }}", "}}\\n"),
        ] {
            assert_eq!(run(source).as_deref(), Ok(want), "{source}");
        }
    }

    #[test]
    fn blocks() {
        for (source, want) in [
            (
                "{{if .spec.nope}}a{{else if .spec.replicas}}b{{else}}c{{end}}",
                "b",
            ),
            (
                "{{with .metadata}}{{.name}} in {{$.metadata.namespace}}{{end}}",
                "web in shop",
            ),
            ("{{with .spec.nope}}x{{else}}none{{end}}", "none"),
            ("{{range .spec.ports}}{{.port}},{{end}}", "80,81,"),
            ("{{range .spec.selector}}{{.}}{{end}}", "12"),
            ("{{range .spec.nope}}x{{else}}empty{{end}}", "empty"),
        ] {
            assert_eq!(run(source).as_deref(), Ok(want), "{source}");
        }
    }

    #[test]
    fn what_cannot_be_read_is_refused_at_parse_time() {
        for (source, says) in [
            ("{{ .a | default \"x\" }}", "unknown function \"default\""),
            ("{{ upper .a }}", "unknown function \"upper\""),
            ("{{ $x := .a }}", "variables"),
            ("{{ template \"x\" }}", "not supported"),
            ("{{ if .a }}", "missing {{end}}"),
            ("{{ end }}", "unexpected {{end}}"),
            ("{{ .a", "unclosed"),
            ("{{ .a .b }}", "only a function"),
            ("{{ not }}", "wrong number of arguments for not"),
            ("{{ (print }}", "missing `)`"),
            ("{{ }}", "empty expression"),
        ] {
            let error = Template::parse(source).expect_err(source);
            assert!(error.contains(says), "{source}: {error}");
        }
        let deep = format!("{{{{ {} 1 {} }}}}", "(".repeat(100), ")".repeat(100));
        assert!(Template::parse(&deep).is_err());
    }

    #[test]
    fn missing_values_and_wrong_types_are_errors() {
        for source in [
            "{{.metadata.nope}}",
            "{{.metadata}}",
            "{{index .spec.ports 9}}",
            "{{len .spec.replicas}}",
            "{{lt .metadata.name 1}}",
            "{{range .metadata.name}}{{end}}",
        ] {
            assert!(run(source).is_err(), "{source}");
        }
    }
}
