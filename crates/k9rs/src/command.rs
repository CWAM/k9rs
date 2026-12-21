//! The `:` command grammar, parsed in exactly one place.
//!
//! ```text
//! command  := special | resource { arg }
//! special  := "q" | "quit" | "q!" | "help" | "aliases" | "crd" | "ctx" [name] | "ns" [name]
//! arg      := "-l" selector | "-n" ns | "-A" | "/" filter… | "@" context | namespace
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

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `:q`, `:quit`, `:q!`.
    Quit,
    /// `:help`.
    Help,
    /// `:aliases`.
    Aliases,
    /// `:crd`.
    Crd,
    /// `:pf`, `:portforwards`.
    PortForwards,
    /// `:ctx [name]`.
    Ctx(Option<String>),
    /// `:ns [name]`.
    Ns(Option<NsArg>),
    /// Anything else: a resource list.
    Resource(ResourceCmd),
}

/// Parse a command line (without the leading `:`). `None` for empty input.
pub fn parse(input: &str) -> Option<Command> {
    let input = input.trim().trim_start_matches(':').trim();
    if input.is_empty() {
        return None;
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
    let ns_arg = |s: &str| {
        if matches!(s, "all" | "*" | "-A") {
            NsArg::All
        } else {
            NsArg::Named(s.to_owned())
        }
    };
    match first {
        "q" | "quit" | "q!" | "exit" => return Some(Command::Quit),
        "help" | "?" => return Some(Command::Help),
        "aliases" | "alias" | "a" => return Some(Command::Aliases),
        "crd" | "crds" => return Some(Command::Crd),
        "pf" | "portforward" | "portforwards" => return Some(Command::PortForwards),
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
