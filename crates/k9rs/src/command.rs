//! The `:` command grammar, parsed in exactly one place.
//!
//! ```text
//! command  := special | resource { arg }
//! panel    := ("pulses" | "pu") [namespace] | "capacity" | "cap" | "pipe"
//! special  := "q" | "quit" | "q!" | "help" | "aliases" | "crd" | "history" | "ctx" [name] | "ns" [nss]
//! xray     := "xray" resource [namespace]
//! diff     := "diff" resource "/" name side [side] ["-n" namespace]
//! side     := namespace | "@" context
//! arg      := "-l" selector | "-n" nss | "-A" | "/" filter… | "@" context | nss
//! resource := kind { "," kind }        (several kinds share one table)
//! nss      := namespace { "," namespace }
//! ```
//!
//! Examples: `pods kube-system`, `deploy -l app=web /nginx @prod`, `ctx prod`.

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
    Capacity,
    /// `:pipe` (also the `|` key of the log view).
    Pipe,
    /// `:jaq` (also the `E` key of the log view): filter JSON log lines.
    Jaq,
    /// `:logs -l <selector>`, `:logs /<regex>`: the logs of several pods.
    Logs(LogsCmd),
    /// `:ctx [name]`.
    Ctx(Option<String>),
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

/// Which pods `:logs` reads; at least one of `selector` and `name` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogsCmd {
    /// `-l`: label selector, or empty.
    pub selector: String,
    /// `/regex` the pod name must match.
    pub name: Option<String>,
    /// Namespace override.
    pub namespace: Option<NsArg>,
}

const LOGS_USAGE: &str = "usage: :logs -l <selector> | /<regex> [namespace|-A]";

/// The arguments of `:logs`. The regex is one word starting with `/`.
fn parse_logs(args: &str) -> Command {
    let usage = || Command::Invalid(LOGS_USAGE.to_owned());
    let mut cmd = LogsCmd::default();
    let mut words = args.split_whitespace();
    while let Some(word) = words.next() {
        match word {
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

/// Parse a command line (without the leading `:`). `None` for empty input.
pub fn parse(input: &str) -> Option<Command> {
    let input = input.trim().trim_start_matches(':').trim();
    if input.is_empty() {
        return None;
    }
    let (first, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    if let Some(verb) = ["create", "apply", "cp"].into_iter().find(|v| *v == first) {
        return Some(Command::Workflow {
            verb,
            args: args.trim().to_owned(),
        });
    }
    if first == "logs" {
        return Some(parse_logs(args));
    }
    // The filter swallows the rest of the line, so cut it off first.
    let (head, filter) = match input
        .find(" /")
        .or_else(|| input.starts_with('/').then_some(0))
    {
        Some(i) => {
            let f = input[i..].trim().trim_start_matches('/').trim();
            (input[..i].trim(), (!f.is_empty()).then(|| f.to_owned()))
        }
        None => (input, None),
    };
    let mut toks = head.split_whitespace();
    let first = toks.next()?;
    let rest: Vec<&str> = toks.collect();
    let ns_arg = NsArg::parse;
    match first {
        "diff" => return Some(parse_diff(&rest)),
        "warnings" => return Some(Command::Warnings),
        "readonly" | "ro" => {
            return Some(match rest.first().copied() {
                None => Command::ReadOnly(ReadOnlyArg::Toggle),
                Some("on") => Command::ReadOnly(ReadOnlyArg::On),
                Some("off") => Command::ReadOnly(ReadOnlyArg::Off),
                Some(_) => Command::Invalid("usage: :readonly [on|off]".to_owned()),
            });
        }
        "xray" => {
            return Some(match rest.first() {
                Some(kind) => Command::Xray {
                    kind: (*kind).to_owned(),
                    namespace: rest.get(1).map(|s| ns_arg(s)),
                },
                None => Command::Invalid("usage: :xray <kind> [ns]".to_owned()),
            });
        }
        "q" | "quit" | "q!" | "exit" => return Some(Command::Quit),
        "help" | "?" => return Some(Command::Help),
        "aliases" | "alias" | "a" => return Some(Command::Aliases),
        "crd" | "crds" => return Some(Command::Crd),
        "history" | "hist" => return Some(Command::History),
        "pf" | "portforward" | "portforwards" => return Some(Command::PortForwards),
        "pulses" | "pulse" | "pu" => {
            return Some(Command::Pulses(rest.first().map(|s| ns_arg(s))));
        }
        "capacity" | "cap" => return Some(Command::Capacity),
        k9rs_tui::log_view::PIPE_COMMAND => return Some(Command::Pipe),
        k9rs_tui::log_view::JAQ_COMMAND => return Some(Command::Jaq),
        "ctx" | "context" | "contexts" => {
            return Some(Command::Ctx(rest.first().map(|s| (*s).to_owned())));
        }
        "ns" | "namespace" if !rest.is_empty() || filter.is_none() => {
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
            "-n" => cmd.namespace = it.next().map(ns_arg),
            "-A" | "--all-namespaces" => cmd.namespace = Some(NsArg::All),
            t if t.starts_with('@') && t.len() > 1 => cmd.context = Some(t[1..].to_owned()),
            t if cmd.namespace.is_none() => cmd.namespace = Some(ns_arg(t)),
            _ => {}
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
    fn logs_grammar() {
        let logs = |selector: &str, name: Option<&str>, namespace| {
            Some(Command::Logs(LogsCmd {
                selector: selector.into(),
                name: name.map(str::to_owned),
                namespace,
            }))
        };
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
    fn xray_grammar() {
        assert_eq!(
            parse("xray deploy kube-system"),
            Some(Command::Xray {
                kind: "deploy".into(),
                namespace: Some(NsArg::Named("kube-system".into())),
            })
        );
        assert!(matches!(parse("xray"), Some(Command::Invalid(_))));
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
    fn workflow_commands_keep_paths() {
        assert_eq!(
            parse(":cp web:/etc/hosts /tmp/hosts"),
            Some(Command::Workflow {
                verb: "cp",
                args: "web:/etc/hosts /tmp/hosts".into(),
            })
        );
        assert_eq!(
            parse("create"),
            Some(Command::Workflow {
                verb: "create",
                args: String::new(),
            })
        );
    }

    #[test]
    fn specials() {
        assert_eq!(parse(":q"), Some(Command::Quit));
        assert_eq!(parse("quit"), Some(Command::Quit));
        assert_eq!(parse("ctx"), Some(Command::Ctx(None)));
        assert_eq!(parse("ctx prod"), Some(Command::Ctx(Some("prod".into()))));
        assert_eq!(parse("ns"), Some(Command::Ns(None)));
        assert_eq!(parse("ns all"), Some(Command::Ns(Some(NsArg::All))));
        assert_eq!(
            parse("ns kube-system"),
            Some(Command::Ns(Some(NsArg::Named("kube-system".into()))))
        );
        assert_eq!(parse("aliases"), Some(Command::Aliases));
        assert_eq!(parse("crd"), Some(Command::Crd));
        assert_eq!(parse("pf"), Some(Command::PortForwards));
        assert_eq!(parse("portforwards"), Some(Command::PortForwards));
        assert_eq!(parse("help"), Some(Command::Help));
        assert_eq!(parse("   "), None);
    }

    #[test]
    fn plain_and_namespaced() {
        assert_eq!(res("pods").resource, "pods");
        let r = res("pods kube-system");
        assert_eq!(r.namespace, Some(NsArg::Named("kube-system".into())));
        assert_eq!(res("po -A").namespace, Some(NsArg::All));
        assert_eq!(res("po -n x").namespace, Some(NsArg::Named("x".into())));
    }

    #[test]
    fn comma_lists() {
        let many = |v: &[&str]| NsArg::Many(v.iter().map(|s| (*s).to_owned()).collect());
        assert_eq!(res("pods a,b").namespace, Some(many(&["a", "b"])));
        assert_eq!(res("pods -n a,b,a").namespace, Some(many(&["a", "b"])));
        assert_eq!(res("pods a,").namespace, Some(NsArg::Named("a".into())));
        assert_eq!(res("pods a,all").namespace, Some(NsArg::All));
        assert_eq!(parse("ns a,b"), Some(Command::Ns(Some(many(&["a", "b"])))));
        let r = res("pods,svc,deploy,svc kube-system /x");
        assert_eq!(r.kinds(), ["pods", "svc", "deploy"]);
        assert_eq!(r.filter.as_deref(), Some("x"));
        assert_eq!(res("apps/v1/deployments").kinds(), ["apps/v1/deployments"]);
        assert_eq!(parse("history"), Some(Command::History));
    }

    #[test]
    fn full_line() {
        let r = res("deploy default -l app=web,tier=fe @prod /ngi nx");
        assert_eq!(r.resource, "deploy");
        assert_eq!(r.namespace, Some(NsArg::Named("default".into())));
        assert_eq!(r.selector.as_deref(), Some("app=web,tier=fe"));
        assert_eq!(r.context.as_deref(), Some("prod"));
        assert_eq!(r.filter.as_deref(), Some("ngi nx"));
    }

    #[test]
    fn gvr_and_filter_only() {
        assert_eq!(res("apps/v1/deployments").resource, "apps/v1/deployments");
        let r = res("pods /web");
        assert_eq!(r.filter.as_deref(), Some("web"));
        assert!(r.namespace.is_none());
    }
}
