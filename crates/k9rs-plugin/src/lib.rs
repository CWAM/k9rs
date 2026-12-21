//! Plugin model. Phase 0 provides only `$VAR` expansion for k9s-style shell
//! plugins (ADR-0006, tier 1); the runner arrives with Phase 2.

use std::collections::BTreeMap;

use k9rs_config::Config;

/// Expand `$NAME` references in `template` using `vars`. Unknown names are left as-is.
pub fn expand_vars(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let name = &after[..end];
        match vars.get(name) {
            Some(v) if !name.is_empty() => out.push_str(v),
            _ => {
                out.push('$');
                out.push_str(name);
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Whether plugins may run mutating commands under `config`.
pub fn plugins_allowed_to_mutate(config: &Config) -> bool {
    !config.read_only
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands() {
        let vars = BTreeMap::from([("NAME".to_owned(), "web".to_owned())]);
        assert_eq!(
            expand_vars("kubectl logs $NAME -n $NS", &vars),
            "kubectl logs web -n $NS"
        );
        assert_eq!(expand_vars("cost $5 $", &vars), "cost $5 $");
    }
}
