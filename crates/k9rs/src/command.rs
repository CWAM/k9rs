//! The `:` command grammar and the one registry of commands: the parser,
//! `:help`, tab completion and the command palette all read [`COMMANDS`].
//!
//! ```text
//! command  := special | resource { arg }
//! panel    := ("pulses" | "pu") [namespace] | ("capacity" | "cap") [namespace] | "pipe"
//! special  := "q" | "quit" | "q!" | "help" | "aliases" | "crd" | "history" | "ctx" [name] | "ns" [nss]
//! xray     := "xray" resource [namespace]
//! logs     := "logs" ["-p"] ["-l" selector] ["/" regex] [nss | "-n" nss | "-A"]
//! diff     := "diff" resource "/" name side [side] ["-n" namespace]
//! side     := namespace | "@" context
//! arg      := "-l" selector | key=value | "-n" nss | "-A" | "@" context | nss
//!           | "-f" fuzzy | "/" filter
//! selector := word | "'" words "'"
//! resource := kind { "," kind }        (several kinds share one table)
//! nss      := namespace { "," namespace }
//! ```
//!
//! Arguments come in any order. A `/filter` may contain spaces: it runs to the
//! next `-l`, `-n`, `-A`, `@context` or `/`, or to the end of the line (`-f`
//! does not end it, being fuzzy filter syntax). Quote it (`/'a @b'`) to keep
//! those words in it. A later argument of a kind replaces an earlier one, so
//! what is typed after an alias overrides the alias.
//!
//! Examples: `pods kube-system`, `deploy /nginx web -l app=web @prod`.

use std::collections::BTreeMap;

use k9rs_tui::{LayoutOp, Split};

/// What a built-in command does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// Leave k9rs.
    Quit,
    /// New tab, or go to a tab.
    Tab,
    /// Close the tab.
    TabClose,
    /// Next tab.
    TabNext,
    /// Previous tab.
    TabPrev,
    /// Split into panes stacked on top of each other.
    Split,
    /// Split into panes side by side.
    VSplit,
    /// Close the pane.
    Close,
    /// Focus the next pane.
    Focus,
    /// Problems in the configuration files.
    Warnings,
    /// Switch read-only mode.
    ReadOnly,
    /// Help.
    Help,
    /// The alias list.
    Aliases,
    /// Custom resource definitions.
    Crd,
    /// Visited views.
    History,
    /// Port-forwards.
    PortForwards,
    /// Cluster health tiles.
    Pulses,
    /// Requests and usage per node.
    Capacity,
    /// Pipe log lines into a command.
    Pipe,
    /// Filter JSON log lines with `jaq`.
    Jaq,
    /// Every container's logs, or one.
    AllContainers,
    /// Logs of several pods.
    Logs,
    /// Contexts.
    Ctx,
    /// Pin a context to a key.
    Pin,
    /// Remove a pin.
    Unpin,
    /// Namespaces.
    Ns,
    /// Relationship tree.
    Xray,
    /// Compare two objects.
    Diff,
    /// The schema of a kind.
    Explain,
    /// Why the selected object is not healthy.
    Why,
    /// The selected object's state changes.
    Timeline,
    /// Create from a template.
    Create,
    /// Apply a manifest.
    Apply,
    /// Copy files.
    Cp,
    /// Helm releases (parsed like a resource).
    Helm,
}

/// One built-in command.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    /// What it does.
    pub verb: Verb,
    /// The words that run it; the first one is offered by completion.
    pub names: &'static [&'static str],
    /// The arguments, for help.
    pub args: &'static str,
    /// One line of help.
    pub help: &'static str,
    /// It does nothing useful without arguments: the palette types it into the
    /// prompt instead of running it.
    pub needs_args: bool,
    /// Offered everywhere (not only meaningful inside one view).
    pub everywhere: bool,
}

const fn spec(
    verb: Verb,
    names: &'static [&'static str],
    args: &'static str,
    help: &'static str,
) -> CommandSpec {
    CommandSpec {
        verb,
        names,
        args,
        help,
        needs_args: false,
        everywhere: true,
    }
}

impl CommandSpec {
    const fn needs_args(mut self) -> Self {
        self.needs_args = true;
        self
    }

    const fn local(mut self) -> Self {
        self.everywhere = false;
        self
    }

    /// The name offered by completion and the palette.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.names[0]
    }
}

/// Every built-in command.
pub const COMMANDS: &[CommandSpec] = &[
    spec(
        Verb::Ctx,
        &["ctx", "context", "contexts"],
        "[name]",
        "list or switch contexts",
    ),
    spec(
        Verb::Pin,
        &["pin"],
        "[context]",
        "pin a context to alt-1…alt-9",
    ),
    spec(
        Verb::Unpin,
        &["unpin"],
        "[context]",
        "remove a pinned context",
    ),
    spec(
        Verb::Ns,
        &["ns", "namespace"],
        "[name|a,b|all]",
        "list or switch namespaces",
    ),
    spec(
        Verb::Aliases,
        &["aliases", "alias", "a"],
        "",
        "resource aliases",
    ),
    spec(
        Verb::Crd,
        &["crd", "crds"],
        "",
        "custom resource definitions",
    ),
    spec(Verb::Helm, &["helm"], "[ns]", "helm releases"),
    spec(
        Verb::Tab,
        &["tab"],
        "[command|number]",
        "open a tab (of this view or a command), or go to one",
    ),
    spec(Verb::TabClose, &["tabclose"], "", "close the tab"),
    spec(Verb::TabNext, &["tabnext", "tabn"], "", "next tab"),
    spec(Verb::TabPrev, &["tabprev", "tabp"], "", "previous tab"),
    spec(
        Verb::Split,
        &["split"],
        "[command]",
        "split into panes above each other",
    ),
    spec(
        Verb::VSplit,
        &["vsplit"],
        "[command]",
        "split into panes side by side",
    ),
    spec(Verb::Close, &["close"], "", "close the pane"),
    spec(Verb::Focus, &["focus"], "", "focus the next pane"),
    spec(Verb::Xray, &["xray"], "<kind> [ns]", "relationship tree").needs_args(),
    spec(
        Verb::Diff,
        &["diff"],
        "kind/name ns|@ctx …",
        "compare two objects",
    )
    .needs_args(),
    spec(
        Verb::Explain,
        &["explain"],
        "[kind[.field]]",
        "browse the schema of a kind",
    ),
    spec(
        Verb::Why,
        &["why"],
        "",
        "why the selected object is not healthy",
    )
    .local(),
    spec(
        Verb::Timeline,
        &["timeline"],
        "",
        "the selected object's state changes this session",
    )
    .local(),
    spec(
        Verb::Pulses,
        &["pulses", "pulse", "pu"],
        "[ns]",
        "live cluster health tiles",
    ),
    spec(
        Verb::Capacity,
        &["capacity", "cap"],
        "[ns|all]",
        "requests, limits and usage per node",
    ),
    spec(
        Verb::PortForwards,
        &["pf", "portforward", "portforwards"],
        "",
        "port-forwards",
    ),
    spec(Verb::History, &["history", "hist"], "", "visited views"),
    spec(
        Verb::Create,
        &["create"],
        "[kind]",
        "create from a template in $EDITOR",
    ),
    spec(
        Verb::Apply,
        &["apply"],
        "<file>",
        "server-side apply a manifest",
    )
    .needs_args(),
    spec(
        Verb::Cp,
        &["cp"],
        "[ns/]pod[:c]:/path local",
        "copy files (or the reverse)",
    )
    .needs_args(),
    spec(
        Verb::ReadOnly,
        &["readonly", "ro"],
        "[on|off]",
        "switch read-only mode",
    ),
    spec(
        Verb::Warnings,
        &["warnings"],
        "",
        "problems in the config files",
    ),
    spec(Verb::Help, &["help", "?"], "", "help"),
    spec(Verb::Quit, &["q", "quit", "q!", "exit"], "", "quit"),
    spec(
        Verb::Pipe,
        &[k9rs_tui::log_view::PIPE_COMMAND],
        "",
        "pipe the shown log lines",
    )
    .local(),
    spec(
        Verb::Logs,
        &["logs"],
        "[-p] -l <sel> | /<regex> [ns]",
        "logs of several pods",
    )
    .needs_args(),
    spec(
        Verb::Jaq,
        &[k9rs_tui::log_view::JAQ_COMMAND],
        "",
        "jaq expression over JSON lines (log view)",
    ),
    spec(
        Verb::AllContainers,
        &[k9rs_tui::log_view::ALL_CONTAINERS_COMMAND],
        "",
        "all containers' logs, or one (log view)",
    )
    .local(),
];

/// The built-in command `word` names.
#[must_use]
pub fn lookup(word: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.names.contains(&word))
}

/// Replace a leading alias by what it stands for, k9s style: an alias may have
/// arguments (`pp: pods -l app=x`) and may name another alias. Arguments typed
/// after it win over its own.
///
/// # Errors
/// When the aliases refer to each other in a circle.
pub fn expand_aliases(input: &str, aliases: &BTreeMap<String, String>) -> Result<String, String> {
    let mut line = input.trim().trim_start_matches(':').trim().to_owned();
    let mut seen: Vec<String> = Vec::new();
    loop {
        let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((&line, ""));
        if lookup(first).is_some() {
            break;
        }
        let Some(target) = aliases.get(first) else {
            break;
        };
        let target = target.trim().trim_start_matches(':').trim();
        let next = target.split_whitespace().next().unwrap_or_default();
        // `pods: pods -l x` adds arguments to the resource of the same name.
        let done = next == first;
        if !done && seen.iter().any(|s| s == next) {
            return Err(format!(
                "alias {first:?} goes in a circle: {} → {next}",
                seen.join(" → ")
            ));
        }
        seen.push(first.to_owned());
        // The alias's filter goes last, or it would swallow what was typed;
        // a typed filter replaces it.
        let has_filter = |s: &str| s.split_whitespace().any(|t| t.starts_with('/'));
        let (head, filter) = match target.find(" /") {
            Some(i) => target.split_at(i),
            None => (target, ""),
        };
        let filter = if has_filter(rest) { "" } else { filter };
        let merged = format!("{head} {}{filter}", rest.trim());
        merged.trim().clone_into(&mut line);
        if done {
            break;
        }
    }
    Ok(line)
}

/// The kind `input` names: through the user's aliases, else as it is. The one
/// resolver of the `:` prompt and the headless modes.
#[must_use]
pub fn resolve_kind(
    discovery: &k9rs_kube::Discovery,
    aliases: &BTreeMap<String, String>,
    input: &str,
) -> Option<k9rs_core::Gvr> {
    let expanded = expand_aliases(input, aliases).ok()?;
    expanded
        .split_whitespace()
        .next()
        .and_then(|target| discovery.resolve(target))
        .or_else(|| discovery.resolve(input))
}

/// A namespace argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NsArg {
    /// `-A`, `all` or `*`.
    All,
    /// A named namespace.
    Named(String),
    /// `ns1,ns2`: several namespaces at once (never fewer than two).
    Many(Vec<String>),
}

impl NsArg {
    /// Parse `all`, `*`, `-A`, a namespace or a comma-separated list of them.
    /// `all` anywhere in a list means all namespaces.
    pub fn parse(s: &str) -> Self {
        let mut names: Vec<String> = Vec::new();
        for part in s.split(',').filter(|p| !p.is_empty()) {
            if matches!(part, "all" | "*" | "-A") {
                return Self::All;
            }
            if !names.iter().any(|n| n == part) {
                names.push(part.to_owned());
            }
        }
        match names.len() {
            0 => Self::Named(s.to_owned()),
            1 => Self::Named(names.remove(0)),
            _ => Self::Many(names),
        }
    }
}

/// A resource-list request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceCmd {
    /// Alias, plural, kind or GVR as typed.
    pub resource: String,
    /// Namespace override.
    pub namespace: Option<NsArg>,
    /// `-l` label selector.
    pub selector: Option<String>,
    /// `--fields` field selector (`status.phase=Failed`), applied by k9rs.
    pub fields: Option<String>,
    /// `/text` filter (rest of the line).
    pub filter: Option<String>,
    /// `@context` to switch to first.
    pub context: Option<String>,
}

impl ResourceCmd {
    /// The kinds of a `pods,svc,deploy` list; one entry for a plain kind.
    pub fn kinds(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for k in self.resource.split(',').filter(|k| !k.is_empty()) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
        out
    }
}

/// The argument of `:readonly`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyArg {
    /// No argument: the other mode.
    Toggle,
    /// `on`.
    On,
    /// `off`.
    Off,
}

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `:q`, `:quit`, `:q!`.
    Quit,
    /// `:tab`, `:split`, `:close` and friends.
    Layout {
        /// What to change.
        op: LayoutOp,
        /// The command to run in the new pane, as typed.
        then: Option<String>,
    },
    /// `:warnings`: problems in the configuration files.
    Warnings,
    /// `:readonly [on|off]`, `:ro`.
    ReadOnly(ReadOnlyArg),
    /// `:help`.
    Help,
    /// `:aliases`.
    Aliases,
    /// `:crd`.
    Crd,
    /// `:history`.
    History,
    /// `:pf`, `:portforwards`.
    PortForwards,
    /// `:pulses [ns]`, `:pu`.
    Pulses(Option<NsArg>),
    /// `:capacity`, `:cap`.
    Capacity(Option<NsArg>),
    /// `:pipe` (also the `|` key of the log view).
    Pipe,
    /// `:jaq` (also the `E` key of the log view): filter JSON log lines.
    Jaq,
    /// `:all-containers` (also the `a` key of the log view).
    AllContainers,
    /// `:logs -l <selector>`, `:logs /<regex>`: the logs of several pods.
    Logs(LogsCmd),
    /// `:ctx [name]`.
    Ctx(Option<String>),
    /// `:pin [context]`.
    Pin(Option<String>),
    /// `:unpin [context]`.
    Unpin(Option<String>),
    /// `:ns [name]`.
    Ns(Option<NsArg>),
    /// `:xray <kind> [ns]`.
    Xray {
        /// Alias of the root kind.
        kind: String,
        /// Namespace override.
        namespace: Option<NsArg>,
    },
    /// `:diff kind/name side [side]`.
    Diff(DiffCmd),
    /// `:explain [kind[.field.path]]`.
    Explain(Option<String>),
    /// `:why`: the why view of the selected row.
    Why,
    /// `:timeline`: the timeline of the selected row.
    Timeline,
    /// `:create`, `:apply` or `:cp`, with the rest of the line as typed.
    Workflow {
        /// `create`, `apply` or `cp`.
        verb: &'static str,
        /// Arguments (may contain paths, so no `/filter` is split off).
        args: String,
    },
    /// A known command with bad arguments: the usage to show.
    Invalid(String),
    /// Anything else: a resource list.
    Resource(ResourceCmd),
}

/// What a command does to the view stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opens {
    /// No view of its own.
    Nothing,
    /// Pushes a view.
    View,
    /// Pushes a view that the history reopens by running the command again;
    /// other views record their own history entry.
    Rerun,
}

impl Command {
    /// What this command does to the view stack: the one list of the commands
    /// that open views. Whether it can right now (the kind exists, there is
    /// something to show) is for the controller to say.
    pub fn opens(&self) -> Opens {
        match self {
            Self::Resource(r) if crate::helm_view::is_helm_alias(&r.resource) => Opens::Rerun,
            Self::Xray { .. }
            | Self::PortForwards
            | Self::Pulses(_)
            | Self::Capacity(_)
            | Self::Logs(_)
            | Self::Aliases
            | Self::Ctx(None) => Opens::Rerun,
            Self::Resource(_)
            | Self::Warnings
            | Self::Help
            | Self::Crd
            | Self::History
            | Self::Explain(_)
            | Self::Why
            | Self::Timeline
            | Self::Diff(_)
            | Self::Ns(None) => Opens::View,
            Self::Quit
            | Self::Layout { .. }
            | Self::ReadOnly(_)
            | Self::Pipe
            | Self::Jaq
            | Self::AllContainers
            | Self::Ctx(Some(_))
            | Self::Pin(_)
            | Self::Unpin(_)
            | Self::Ns(Some(_))
            | Self::Workflow { .. }
            | Self::Invalid(_) => Opens::Nothing,
        }
    }
}

/// Which pods `:logs` reads; at least one of `selector` and `name` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogsCmd {
    /// `-l`: label selector, or empty.
    pub selector: String,
    /// `/regex` the pod name must match.
    pub name: Option<String>,
    /// `-p`: the previous instances of restarted containers.
    pub previous: bool,
    /// Namespace override.
    pub namespace: Option<NsArg>,
}

const LOGS_USAGE: &str = "usage: :logs [-p] -l <selector> | /<regex> [namespace|-A]";

/// The arguments of `:logs`. The regex is one word starting with `/`.
fn parse_logs(args: &str) -> Command {
    let usage = || Command::Invalid(LOGS_USAGE.to_owned());
    let mut cmd = LogsCmd::default();
    let mut words = args.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "-p" | "--previous" => cmd.previous = true,
            "-l" => match words.next() {
                Some(s) => s.clone_into(&mut cmd.selector),
                None => return usage(),
            },
            "-n" => match words.next() {
                Some(s) => cmd.namespace = Some(NsArg::parse(s)),
                None => return usage(),
            },
            "-A" | "--all-namespaces" => cmd.namespace = Some(NsArg::All),
            w if w.starts_with('/') && w.len() > 1 => {
                if let Err(e) = regex::Regex::new(&w[1..]) {
                    let why = e.to_string();
                    let why = why.lines().last().unwrap_or_default();
                    return Command::Invalid(format!("bad pod name regex: {why}"));
                }
                cmd.name = Some(w[1..].to_owned());
            }
            w if !w.starts_with(['-', '/']) && cmd.namespace.is_none() => {
                cmd.namespace = Some(NsArg::parse(w));
            }
            _ => return usage(),
        }
    }
    if cmd.selector.is_empty() && cmd.name.is_none() {
        return usage();
    }
    Command::Logs(cmd)
}

/// The commands about tabs and panes; `None` for any other verb.
fn parse_layout(verb: Verb, args: &str) -> Option<Command> {
    let then = Some(args.trim_start_matches(':').to_owned()).filter(|a| !a.is_empty());
    let (op, then) = match verb {
        Verb::Tab => match then.as_deref().and_then(|a| a.parse().ok()) {
            Some(n) => (LayoutOp::GoTab(n), None),
            None => (LayoutOp::NewTab, then),
        },
        Verb::Split => (LayoutOp::Split(Split::Stacked), then),
        Verb::VSplit => (LayoutOp::Split(Split::SideBySide), then),
        Verb::TabClose => (LayoutOp::CloseTab, None),
        Verb::TabNext => (LayoutOp::NextTab, None),
        Verb::TabPrev => (LayoutOp::PrevTab, None),
        Verb::Close => (LayoutOp::ClosePane, None),
        Verb::Focus => (LayoutOp::FocusNext, None),
        _ => return None,
    };
    Some(Command::Layout { op, then })
}

/// One side of a `:diff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSide {
    /// A namespace of the current cluster.
    Namespace(String),
    /// `@context`.
    Context(String),
}

/// A `:diff` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffCmd {
    /// Alias of the kind.
    pub resource: String,
    /// Object name.
    pub name: String,
    /// First (old) side; with no second side it is compared to the current
    /// namespace.
    pub left: DiffSide,
    /// Second (new) side.
    pub right: Option<DiffSide>,
    /// `-n`: namespace to look in when comparing contexts.
    pub namespace: Option<String>,
}

const DIFF_USAGE: &str = "usage: :diff <kind>/<name> <ns|@context> [<ns|@context>] [-n ns]";

fn parse_diff(args: &[&str]) -> Command {
    let usage = || Command::Invalid(DIFF_USAGE.to_owned());
    let mut it = args.iter().copied();
    let Some((resource, name)) = it.next().and_then(|t| t.rsplit_once('/')) else {
        return usage();
    };
    let mut sides = Vec::new();
    let mut namespace = None;
    while let Some(t) = it.next() {
        match t {
            "-n" => namespace = it.next().map(str::to_owned),
            t => match t.strip_prefix('@') {
                Some("") => return usage(),
                Some(ctx) => sides.push(DiffSide::Context(ctx.to_owned())),
                None => sides.push(DiffSide::Namespace(t.to_owned())),
            },
        }
    }
    if resource.is_empty() || name.is_empty() || sides.is_empty() || sides.len() > 2 {
        return usage();
    }
    let mut sides = sides.into_iter();
    match sides.next() {
        Some(left) => Command::Diff(DiffCmd {
            resource: resource.to_owned(),
            name: name.to_owned(),
            left,
            right: sides.next(),
            namespace,
        }),
        None => usage(),
    }
}

/// The words of `s` with where each starts.
fn words(s: &str) -> Vec<(usize, &str)> {
    s.split_whitespace()
        .map(|w| (w.as_ptr() as usize - s.as_ptr() as usize, w))
        .collect()
}

/// Does this word end a `/filter` that is being read?
fn ends_filter(word: &str) -> bool {
    matches!(word, "-l" | "--fields" | "-n" | "-A" | "--all-namespaces")
        || word.len() > 1 && word.starts_with(['@', '/'])
}

/// `'text'` or `"text"` at the start of `s`, closed before a space or the end:
/// the text and how many bytes it took.
fn quoted(s: &str) -> Option<(&str, usize)> {
    let quote = s.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let end = s[1..].find(quote)? + 1;
    s[end + 1..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace)
        .then(|| (&s[1..end], end + 1))
}

/// Split a line into its arguments and its filter.
fn split_line(input: &str) -> (Vec<&str>, Option<String>) {
    let mut args = Vec::new();
    let mut filter = None;
    let mut rest = input;
    while let Some(&(at, word)) = words(rest).first() {
        let from = &rest[at..];
        if let Some(text) = from.strip_prefix('/') {
            let (text, used) = if let Some((text, used)) = quoted(text) {
                (text, used + 1)
            } else {
                let end = words(from)
                    .into_iter()
                    .skip(1)
                    // A lone `/` always takes the word after it.
                    .skip(usize::from(word == "/"))
                    .find(|(_, w)| ends_filter(w))
                    .map_or(from.len(), |(i, _)| i);
                (from[1..end].trim(), end)
            };
            filter = (!text.is_empty()).then(|| text.to_owned());
            rest = &from[used..];
        } else if let Some((text, used)) = quoted(from) {
            args.push(text);
            rest = &from[used..];
        } else {
            args.push(word);
            rest = &from[word.len()..];
        }
    }
    (args, filter)
}

/// Parse a command line (without the leading `:`). `None` for empty input.
pub fn parse(input: &str) -> Option<Command> {
    let input = input.trim().trim_start_matches(':').trim();
    let (first, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let verb = lookup(first).map(|c| c.verb);
    // File paths: no `/filter` is split off.
    let workflow = |verb| {
        Some(Command::Workflow {
            verb,
            args: args.trim().to_owned(),
        })
    };
    match verb {
        Some(Verb::Create) => return workflow("create"),
        Some(Verb::Apply) => return workflow("apply"),
        Some(Verb::Cp) => return workflow("cp"),
        Some(Verb::Logs) => return Some(parse_logs(args)),
        _ => {}
    }
    if first.is_empty() || first.starts_with('/') {
        return None;
    }
    if let Some(layout) = verb.and_then(|v| parse_layout(v, args.trim())) {
        return Some(layout);
    }
    let (rest, filter) = split_line(args);
    let ns_arg = NsArg::parse;
    let usage = |verb: Verb| {
        let (name, args) = COMMANDS
            .iter()
            .find(|c| c.verb == verb)
            .map_or(("", ""), |c| (c.name(), c.args));
        Command::Invalid(format!("usage: :{name} {args}"))
    };
    match verb {
        Some(Verb::Diff) => return Some(parse_diff(&rest)),
        Some(Verb::Explain) => {
            return Some(Command::Explain(rest.first().map(|s| (*s).to_owned())));
        }
        Some(Verb::Warnings) => return Some(Command::Warnings),
        Some(Verb::Why) => return Some(Command::Why),
        Some(Verb::Timeline) => return Some(Command::Timeline),
        Some(Verb::ReadOnly) => {
            return Some(match rest.first().copied() {
                None => Command::ReadOnly(ReadOnlyArg::Toggle),
                Some("on") => Command::ReadOnly(ReadOnlyArg::On),
                Some("off") => Command::ReadOnly(ReadOnlyArg::Off),
                Some(_) => usage(Verb::ReadOnly),
            });
        }
        Some(Verb::Xray) => {
            return Some(match rest.first() {
                Some(kind) => Command::Xray {
                    kind: (*kind).to_owned(),
                    namespace: rest.get(1).map(|s| ns_arg(s)),
                },
                None => usage(Verb::Xray),
            });
        }
        Some(Verb::Quit) => return Some(Command::Quit),
        Some(Verb::Help) => return Some(Command::Help),
        Some(Verb::Aliases) => return Some(Command::Aliases),
        Some(Verb::Crd) => return Some(Command::Crd),
        Some(Verb::History) => return Some(Command::History),
        Some(Verb::PortForwards) => return Some(Command::PortForwards),
        Some(Verb::Pulses) => return Some(Command::Pulses(rest.first().map(|s| ns_arg(s)))),
        Some(Verb::Capacity) => {
            return Some(Command::Capacity(rest.first().map(|s| ns_arg(s))));
        }
        Some(Verb::Pipe) => return Some(Command::Pipe),
        Some(Verb::Jaq) => return Some(Command::Jaq),
        Some(Verb::AllContainers) => return Some(Command::AllContainers),
        Some(Verb::Pin) => {
            return Some(Command::Pin(rest.first().map(|s| (*s).to_owned())));
        }
        Some(Verb::Unpin) => {
            return Some(Command::Unpin(rest.first().map(|s| (*s).to_owned())));
        }
        Some(Verb::Ctx) => {
            return Some(Command::Ctx(rest.first().map(|s| (*s).to_owned())));
        }
        Some(Verb::Ns) if !rest.is_empty() || filter.is_none() => {
            return Some(Command::Ns(rest.first().map(|s| ns_arg(s))));
        }
        _ => {}
    }
    let mut cmd = ResourceCmd {
        resource: first.to_owned(),
        filter,
        ..ResourceCmd::default()
    };
    let mut it = rest.into_iter();
    while let Some(t) = it.next() {
        match t {
            "-l" => cmd.selector = it.next().map(str::to_owned),
            "--fields" => cmd.fields = it.next().map(str::to_owned),
            "-n" => cmd.namespace = it.next().map(ns_arg),
            "-A" | "--all-namespaces" => cmd.namespace = Some(NsArg::All),
            "-f" => cmd.filter = it.next().map(|f| format!("-f {f}")).or(cmd.filter),
            t if t.starts_with('@') && t.len() > 1 => cmd.context = Some(t[1..].to_owned()),
            // k9s: `app=web` is a selector; namespaces cannot contain `=`.
            t if t.contains('=') => {
                cmd.selector = Some(t.strip_prefix("-l").unwrap_or(t).to_owned());
            }
            t => cmd.namespace = Some(ns_arg(t)),
        }
    }
    Some(Command::Resource(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(s: &str) -> ResourceCmd {
        match parse(s) {
            Some(Command::Resource(r)) => r,
            other => panic!("not a resource command: {other:?}"),
        }
    }

    #[test]
    fn commands_that_are_not_resources() {
        let text = |s: &str| Some(s.to_owned());
        let named = |s: &str| NsArg::Named(s.into());
        let layout = |op, then: Option<&str>| Command::Layout {
            op,
            then: then.map(str::to_owned),
        };
        let workflow = |verb, args: &str| Command::Workflow {
            verb,
            args: args.into(),
        };
        for (line, want) in [
            (":q", Command::Quit),
            ("quit", Command::Quit),
            ("pin", Command::Pin(None)),
            ("unpin prod", Command::Unpin(text("prod"))),
            ("ctx", Command::Ctx(None)),
            ("ctx prod", Command::Ctx(text("prod"))),
            ("ns", Command::Ns(None)),
            ("ns all", Command::Ns(Some(NsArg::All))),
            ("ns kube-system", Command::Ns(Some(named("kube-system")))),
            ("aliases", Command::Aliases),
            ("crd", Command::Crd),
            ("pf", Command::PortForwards),
            ("portforwards", Command::PortForwards),
            ("help", Command::Help),
            ("history", Command::History),
            (
                "xray deploy kube-system",
                Command::Xray {
                    kind: "deploy".into(),
                    namespace: Some(named("kube-system")),
                },
            ),
            (
                ":cp web:/etc/hosts /tmp/hosts",
                workflow("cp", "web:/etc/hosts /tmp/hosts"),
            ),
            ("create", workflow("create", "")),
            (":tab", layout(LayoutOp::NewTab, None)),
            ("tab 2", layout(LayoutOp::GoTab(2), None)),
            (
                "tab :pods kube-system /web x",
                layout(LayoutOp::NewTab, Some("pods kube-system /web x")),
            ),
            (
                "vsplit svc",
                layout(LayoutOp::Split(Split::SideBySide), Some("svc")),
            ),
            ("close", layout(LayoutOp::ClosePane, None)),
        ] {
            assert_eq!(parse(line), Some(want), "{line}");
        }
        assert!(matches!(parse("xray"), Some(Command::Invalid(_))));
        assert_eq!(parse("   "), None);
    }

    #[test]
    fn logs_grammar() {
        let logs = |selector: &str, name: Option<&str>, namespace| {
            Some(Command::Logs(LogsCmd {
                selector: selector.into(),
                name: name.map(str::to_owned),
                previous: false,
                namespace,
            }))
        };
        assert_eq!(
            parse(":logs -p /web"),
            Some(Command::Logs(LogsCmd {
                name: Some("web".into()),
                previous: true,
                ..LogsCmd::default()
            }))
        );
        assert_eq!(parse("logs -l app=web"), logs("app=web", None, None));
        assert_eq!(
            parse(":logs /^web-.*x kube-system"),
            logs("", Some("^web-.*x"), Some(NsArg::parse("kube-system")))
        );
        assert_eq!(
            parse("logs -l a=b /c -A"),
            logs("a=b", Some("c"), Some(NsArg::All))
        );
        for bad in ["logs", "logs ns", "logs -l", "logs /(", "logs /a b c"] {
            assert!(matches!(parse(bad), Some(Command::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn diff_grammar() {
        use DiffSide::{Context, Namespace};
        let diff = |s: &str| match parse(s) {
            Some(Command::Diff(d)) => d,
            other => panic!("{s}: {other:?}"),
        };
        let d = diff("diff deploy/web staging prod");
        assert_eq!((d.resource.as_str(), d.name.as_str()), ("deploy", "web"));
        assert_eq!(d.left, Namespace("staging".into()));
        assert_eq!(d.right, Some(Namespace("prod".into())));
        // Context names may contain `/`, `:` and `@`.
        let d = diff(":diff cm/app @admin@a @arn:aws:eks:x:cluster/b -n web");
        assert_eq!(d.left, Context("admin@a".into()));
        assert_eq!(d.right, Some(Context("arn:aws:eks:x:cluster/b".into())));
        assert_eq!(d.namespace.as_deref(), Some("web"));
        assert_eq!(diff("diff cm/app other").right, None);
        for bad in [
            "diff",
            "diff web a b",
            "diff cm/app",
            "diff cm/app a b c",
            "diff cm/ a",
        ] {
            assert!(matches!(parse(bad), Some(Command::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn namespaces_and_comma_lists() {
        let named = |n: &str| NsArg::Named(n.into());
        let many = NsArg::Many(vec!["a".into(), "b".into()]);
        for (line, want) in [
            ("pods kube-system", named("kube-system")),
            ("po -A", NsArg::All),
            ("po -n x", named("x")),
            ("pods a,b", many.clone()),
            ("pods -n a,b,a", many.clone()),
            ("pods a,", named("a")),
            ("pods a,all", NsArg::All),
        ] {
            assert_eq!(res(line).namespace, Some(want), "{line}");
        }
        assert_eq!(res("pods").resource, "pods");
        assert_eq!(res("pods").namespace, None);
        assert_eq!(parse("ns a,b"), Some(Command::Ns(Some(many))));
        let r = res("pods,svc,deploy,svc kube-system /x");
        assert_eq!(r.kinds(), ["pods", "svc", "deploy"]);
        assert_eq!(r.filter.as_deref(), Some("x"));
        assert_eq!(res("apps/v1/deployments").kinds(), ["apps/v1/deployments"]);
    }

    #[test]
    fn arguments_come_in_any_order() {
        let parts = ["kube-system", "/re x", "-l app=x", "@ctx"];
        let mut orders = Vec::new();
        for a in 0..4 {
            for b in (0..4).filter(|b| *b != a) {
                for c in (0..4).filter(|c| *c != a && *c != b) {
                    let d = 6 - a - b - c;
                    orders.push([a, b, c, d]);
                }
            }
        }
        assert_eq!(orders.len(), 24);
        for order in orders {
            // A namespace after the filter belongs to the filter: say `-n`.
            let ns_after = order.iter().position(|i| *i == 1) < order.iter().position(|i| *i == 0);
            let line: Vec<String> = order
                .iter()
                .map(|&i| match (i, ns_after) {
                    (0, true) => format!("-n {}", parts[0]),
                    _ => parts[i].to_owned(),
                })
                .collect();
            let line = format!("pod {}", line.join(" "));
            let r = res(&line);
            assert_eq!(
                r.namespace,
                Some(NsArg::Named("kube-system".into())),
                "{line}"
            );
            assert_eq!(r.filter.as_deref(), Some("re x"), "{line}");
            assert_eq!(r.selector.as_deref(), Some("app=x"), "{line}");
            assert_eq!(r.context.as_deref(), Some("ctx"), "{line}");
        }
    }

    #[test]
    fn filters_keep_their_own_syntax() {
        let filter = |s: &str| res(s).filter.unwrap_or_default();
        assert_eq!(filter("po /-f ngx dep @c"), "-f ngx dep");
        assert_eq!(filter("po /-l app=web nginx -A"), "-l app=web nginx");
        assert_eq!(filter("po / web ns"), "web ns");
        assert_eq!(filter("po /'a @b -l' @c"), "a @b -l");
        assert_eq!(res("po /'a @b' @c").context.as_deref(), Some("c"));
        assert_eq!(filter("po /a /b"), "b");
        assert_eq!(filter("po -f ngx"), "-f ngx");
    }

    #[test]
    fn selectors_without_a_flag_and_quoted() {
        assert_eq!(res("po app=web").selector.as_deref(), Some("app=web"));
        assert_eq!(res("po -lapp=web").selector.as_deref(), Some("app=web"));
        assert_eq!(res("po a!=b ns1").selector.as_deref(), Some("a!=b"));
        let r = res("po -l 'env in (a, b)' ns1");
        assert_eq!(r.selector.as_deref(), Some("env in (a, b)"));
        assert_eq!(r.namespace, Some(NsArg::Named("ns1".into())));
    }

    #[test]
    fn aliases_expand_with_arguments() {
        let aliases: BTreeMap<String, String> = [
            ("pp", "pods -l app=x"),
            ("ppp", "pp kube-system"),
            ("web", "pods /web"),
            ("pods", "pods -l keep=me"),
            ("dp", "apps/v1/deployments"),
            ("a1", "a2"),
            ("a2", "a1 ns"),
            ("self", "self"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let line = |s: &str| expand_aliases(s, &aliases).unwrap();
        let r = res(&line(":ppp @c"));
        assert_eq!(r.resource, "pods");
        assert_eq!(r.namespace, Some(NsArg::Named("kube-system".into())));
        // `pods` is itself an alias with arguments; typed ones come last.
        assert_eq!(r.selector.as_deref(), Some("app=x"));
        assert_eq!(r.context.as_deref(), Some("c"));
        assert_eq!(res(&line("pp ns2 -l b=c")).selector.as_deref(), Some("b=c"));
        let r = res(&line("web ns3"));
        assert_eq!(
            (r.filter.as_deref(), r.namespace),
            (Some("web"), Some(NsArg::Named("ns3".into())))
        );
        assert_eq!(res(&line("web /api")).filter.as_deref(), Some("api"));
        assert_eq!(line("dp"), "apps/v1/deployments");
        assert_eq!(line("self x"), "self x");
        assert_eq!(line("ctx pp"), "ctx pp");
        assert!(
            expand_aliases("a1", &aliases)
                .unwrap_err()
                .contains("circle")
        );
    }

    #[test]
    fn every_command_parses() {
        for c in COMMANDS {
            for name in c.names {
                let parsed = parse(&format!("{name} x/y z"));
                assert!(parsed.is_some(), "{name}");
                if c.verb != Verb::Helm {
                    assert!(!matches!(parsed, Some(Command::Resource(_))), "{name}");
                }
            }
        }
    }
}
