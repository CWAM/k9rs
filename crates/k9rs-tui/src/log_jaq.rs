//! `jaq` (jq) expressions over JSON log lines (k9s #364).
//!
//! An expression is run on every JSON record; what it yields replaces the line,
//! and a record it yields nothing for is hidden. It runs on a [`Worker`] thread,
//! so a heavy one does not freeze the view. Its cost is bounded up front:
//! constructs that loop on their own are rejected, long lines are not
//! evaluated, only a few outputs are taken.
//!
//! jaq cannot be interrupted inside one evaluation, so the application names a
//! worker program ([`set_worker_program`]; k9rs names itself): each
//! expression then runs in a child process, which is killed with the
//! [`Worker`]. Without one the thread evaluates in-process, and a cancelled
//! thread that is inside an evaluation is left to finish on its own.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use jaq_core::data::JustLut;
use jaq_core::load::lex::{Lexer, StrPart, Tok, Token};
use jaq_core::load::{Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Vars, unwrap_valr};
use jaq_json::Val;
use k9rs_core::escape_untrusted;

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

/// The first argument that makes the worker program run [`serve`].
pub const WORKER_ARG: &str = "__jaq-worker";
/// A worker process ends itself when one line takes this long, so that it does
/// not outlive for good a parent that died without killing it.
const ORPHAN_LIMIT: Duration = Duration::from_mins(1);

static WORKER_PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// Evaluate in child processes of `program`, which must call [`serve`] when its
/// first argument is [`WORKER_ARG`]. Only the first call counts.
pub fn set_worker_program(program: PathBuf) {
    let _ = WORKER_PROGRAM.set(program);
}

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
        self.apply_unless(line, &AtomicBool::new(false))
    }

    /// [`Self::apply`], giving up between outputs once `cancel` is set.
    fn apply_unless(&self, line: &str, cancel: &AtomicBool) -> Option<String> {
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
            if out.len() > MAX_OUTPUT || cancel.load(Ordering::Relaxed) {
                break;
            }
        }
        out.map(one_line)
    }
}

/// Worker threads that are still evaluating: the one in use, and any cancelled
/// one that has not reached the end of its line yet.
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// Refuse new expressions while this many threads are busy, so that abandoned
/// ones cannot pile up and take every core.
const MAX_RUNNING: usize = 3;

/// Called by the worker when results are ready.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// One evaluated line.
#[derive(Debug)]
pub struct Evaluated {
    /// The id the line was submitted with.
    pub id: usize,
    /// What [`Jaq::apply`] returned.
    pub output: Option<String>,
    /// How long the evaluation took.
    pub took: Duration,
}

/// Evaluates one expression on the lines sent to it, in order, on a thread or
/// in a child process. Dropping it cancels whatever is still queued; a child
/// is killed, whatever it is doing.
#[derive(Debug)]
pub struct Worker {
    expr: String,
    lines: Sender<(usize, String)>,
    results: Receiver<Evaluated>,
    stop: Stop,
}

#[derive(Debug)]
enum Stop {
    Thread(Arc<AtomicBool>),
    Process(Child),
}

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

fn thread(name: &str, run: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(drop)
        .map_err(|e| format!("cannot start a jaq thread: {e}"))
}

impl Worker {
    /// Start evaluating `expr`, in a child of the program given to
    /// [`set_worker_program`] if there is one. `wake` is called whenever the
    /// lines sent so far have been evaluated.
    ///
    /// # Errors
    /// Those of [`Self::start_in`].
    pub fn start(expr: &str, wake: Option<Wake>) -> Result<Self, String> {
        Self::start_in(WORKER_PROGRAM.get().map(PathBuf::as_path), expr, wake)
    }

    /// [`Self::start`] with the worker program given: `None` evaluates on a
    /// thread of this process.
    ///
    /// # Errors
    /// Those of [`Jaq::compile`], a worker that cannot be started, or too many
    /// cancelled threads that are still running.
    pub fn start_in(
        program: Option<&Path>,
        expr: &str,
        wake: Option<Wake>,
    ) -> Result<Self, String> {
        match program {
            Some(program) => Self::spawn_process(program, expr, wake),
            None => Self::spawn_thread(expr, wake),
        }
    }

    fn spawn_thread(expr: &str, wake: Option<Wake>) -> Result<Self, String> {
        if RUNNING.load(Ordering::SeqCst) >= MAX_RUNNING {
            return Err("earlier jaq expressions are still running; try again later".into());
        }
        let (lines, queue) = channel::<(usize, String)>();
        let (done, results) = channel();
        let (ready, compiled) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let source = expr.to_owned();
        RUNNING.fetch_add(1, Ordering::SeqCst);
        let running = Running;
        thread("jaq", move || {
            let _running = running;
            // A compiled filter cannot move between threads.
            let jaq = match Jaq::compile(&source) {
                Ok(jaq) => jaq,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            while let Ok(mut next) = queue.recv() {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let (id, line) = next;
                    let started = Instant::now();
                    let output = jaq.apply_unless(&line, &stop);
                    let took = started.elapsed();
                    if done.send(Evaluated { id, output, took }).is_err() {
                        return;
                    }
                    match queue.try_recv() {
                        Ok(line) => next = line,
                        Err(_) => break,
                    }
                }
                if let Some(wake) = &wake {
                    wake();
                }
            }
        })?;
        compiled
            .recv()
            .map_err(|_| "jaq failed to compile".to_owned())??;
        Ok(Self {
            expr: expr.to_owned(),
            lines,
            results,
            stop: Stop::Thread(cancel),
        })
    }

    fn spawn_process(program: &Path, expr: &str, wake: Option<Wake>) -> Result<Self, String> {
        // Refused expressions are reported without starting anything.
        Jaq::compile(expr)?;
        let failed = |e: io::Error| format!("cannot start the jaq worker: {e}");
        let mut command = Command::new(program);
        // Not part of the terminal's process group: it ends with its pipes.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .arg(WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cannot talk to the jaq worker".to_owned());
        };
        let (lines, queue) = channel::<(usize, String)>();
        let (done, results) = channel();
        let worker = Self {
            expr: expr.to_owned(),
            lines,
            results,
            stop: Stop::Process(child),
        };
        let source = expr.to_owned();
        // Writing on its own thread: a full pipe must not block the view.
        thread("jaq-write", move || {
            let _ = send_lines(BufWriter::new(input), &source, &queue);
        })?;
        thread("jaq-read", move || {
            let mut output = BufReader::new(output);
            let mut reply = String::new();
            loop {
                reply.clear();
                if !matches!(output.read_line(&mut reply), Ok(n) if n > 0) {
                    return;
                }
                let Some(evaluated) = parse_reply(reply.trim_end_matches('\n')) else {
                    return;
                };
                if done.send(evaluated).is_err() {
                    return;
                }
                if output.buffer().is_empty()
                    && let Some(wake) = &wake
                {
                    wake();
                }
            }
        })?;
        Ok(worker)
    }

    /// The source text.
    pub fn expr(&self) -> &str {
        &self.expr
    }

    /// The child process evaluating the expression, if it has one.
    pub fn process_id(&self) -> Option<u32> {
        match &self.stop {
            Stop::Thread(_) => None,
            Stop::Process(child) => Some(child.id()),
        }
    }

    /// Queue `line`. `false` if the thread is gone.
    pub fn submit(&self, id: usize, line: String) -> bool {
        self.lines.send((id, line)).is_ok()
    }

    /// The next result, waiting at most `patience` for it.
    pub fn result(&self, patience: Duration) -> Option<Evaluated> {
        if patience.is_zero() {
            self.results.try_recv().ok()
        } else {
            self.results.recv_timeout(patience).ok()
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        match &mut self.stop {
            Stop::Thread(cancel) => cancel.store(true, Ordering::Relaxed),
            Stop::Process(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

// The protocol of a worker process: first the expression, as its length in
// bytes on a line of its own and then the text; after that one `id line` per
// log line, answered by `id microseconds output`, where the output is `+text`
// or `-` for none.

fn send_lines(mut to: impl Write, expr: &str, queue: &Receiver<(usize, String)>) -> io::Result<()> {
    writeln!(to, "{}", expr.len())?;
    to.write_all(expr.as_bytes())?;
    to.flush()?;
    while let Ok(mut next) = queue.recv() {
        loop {
            let (id, line) = next;
            // Longer lines are not evaluated: send enough to say so.
            let line = &line[..line.floor_char_boundary(MAX_LINE + 4)];
            if line.contains('\n') {
                writeln!(to, "{id} {}", line.replace('\n', " "))?;
            } else {
                writeln!(to, "{id} {line}")?;
            }
            match queue.try_recv() {
                Ok(line) => next = line,
                Err(_) => break,
            }
        }
        to.flush()?;
    }
    Ok(())
}

fn parse_reply(reply: &str) -> Option<Evaluated> {
    let (id, rest) = reply.split_once(' ')?;
    let (micros, output) = rest.split_once(' ')?;
    let output = match output.strip_prefix('+') {
        Some(text) => Some(text.to_owned()),
        None if output == "-" => None,
        None => return None,
    };
    Some(Evaluated {
        id: id.parse().ok()?,
        output,
        took: Duration::from_micros(micros.parse().ok()?),
    })
}

/// What a worker process does: evaluate the lines from `input` until it closes.
///
/// # Errors
/// The pipes fail, or what arrives is not what [`Worker`] sends.
pub fn serve(input: impl Read, output: impl Write) -> io::Result<()> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut input = BufReader::new(input);
    let mut output = BufWriter::new(output);
    let mut header = String::new();
    input.read_line(&mut header)?;
    let length: usize = header.trim().parse().map_err(|_| bad("length"))?;
    if length > MAX_EXPR {
        return Err(bad("expression too long"));
    }
    let mut expr = vec![0; length];
    input.read_exact(&mut expr)?;
    let expr = String::from_utf8(expr).map_err(|_| bad("expression"))?;
    let jaq = Jaq::compile(&expr).map_err(|e| bad(&e))?;
    // Milliseconds since `born` at which the line in hand was started, plus 1.
    let born = Instant::now();
    let busy = Arc::new(AtomicU64::new(0));
    let watched = Arc::clone(&busy);
    thread("jaq-watchdog", move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let since = watched.load(Ordering::Relaxed);
            let now = born.elapsed().as_millis();
            if since > 0 && now.saturating_sub(u128::from(since)) > ORPHAN_LIMIT.as_millis() {
                std::process::exit(1);
            }
        }
    })
    .map_err(io::Error::other)?;
    let mut request = String::new();
    loop {
        request.clear();
        if input.read_line(&mut request)? == 0 {
            return output.flush();
        }
        let (id, line) = request
            .trim_end_matches('\n')
            .split_once(' ')
            .ok_or_else(|| bad("request"))?;
        let started = Instant::now();
        let at = u64::try_from(born.elapsed().as_millis()).unwrap_or(u64::MAX);
        busy.store(at.saturating_add(1), Ordering::Relaxed);
        let result = jaq.apply(line);
        busy.store(0, Ordering::Relaxed);
        let micros = started.elapsed().as_micros();
        match result {
            Some(text) => writeln!(output, "{id} {micros} +{text}")?,
            None => writeln!(output, "{id} {micros} -")?,
        }
        if input.buffer().is_empty() {
            output.flush()?;
        }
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
    // A JSON string can spell bidi characters as `\u202e`; `|` pipes this.
    if let Cow::Owned(visible) = escape_untrusted(&s) {
        s = visible;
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
    fn the_worker_evaluates_in_order_and_reports_compile_errors() {
        assert!(Worker::start("nope", None).unwrap_err().contains("nope"));
        let w = Worker::start(".a", None).expect("starts");
        for (id, line) in [r#"{"a":1}"#, r#"{"a":2}"#].iter().enumerate() {
            assert!(w.submit(id, (*line).to_owned()));
        }
        for id in 0..2 {
            let r = w.result(Duration::from_secs(10)).expect("a result");
            assert_eq!((r.id, r.output), (id, Some((id + 1).to_string())));
        }
        assert!(w.result(Duration::ZERO).is_none());
    }

    #[test]
    fn a_worker_process_answers_what_it_is_sent() {
        let (lines, queue) = channel();
        lines.send((7, r#"{"a":1}"#.to_owned())).expect("send");
        lines.send((8, r#"{"b":1}"#.to_owned())).expect("send");
        drop(lines);
        let mut sent = Vec::new();
        send_lines(&mut sent, "select(.a) | .a", &queue).expect("written");
        let mut replies = Vec::new();
        serve(sent.as_slice(), &mut replies).expect("served");
        let got: Vec<_> = String::from_utf8(replies)
            .expect("utf8")
            .lines()
            .map(|r| parse_reply(r).expect("a reply"))
            .map(|e| (e.id, e.output))
            .collect();
        assert_eq!(got, [(7, Some("1".to_owned())), (8, None)]);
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
