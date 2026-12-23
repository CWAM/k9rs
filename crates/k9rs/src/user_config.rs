//! What the user's config files say, for the parts of k9rs that need more than
//! the parsed value: per-context settings and their validation.

use std::path::Path;

use k9rs_config::load_context_config;

/// The `proxy.address` of `context`'s config file, as the client wants it.
/// An unreadable file means no proxy here; it is reported on connecting.
///
/// # Errors
/// The address is not an `http://` or `socks5://` URL.
pub fn proxy_url(
    config_dir: &Path,
    cluster: &str,
    context: &str,
) -> Result<Option<http::Uri>, String> {
    let address = load_context_config(config_dir, cluster, context)
        .ok()
        .flatten()
        .and_then(|c| c.proxy)
        .map(|p| p.address.trim().to_owned())
        .filter(|a| !a.is_empty());
    address.map(|a| parse_proxy(&a)).transpose()
}

fn parse_proxy(address: &str) -> Result<http::Uri, String> {
    address
        .parse::<http::Uri>()
        .ok()
        .filter(|u| matches!(u.scheme_str(), Some("http" | "socks5")) && u.host().is_some())
        .ok_or_else(|| {
            // The address may hold a password: do not repeat it.
            "proxy.address of this context is not an http:// or socks5:// URL".to_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_comes_from_the_context_config() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("clusters/c/x");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(proxy_url(d.path(), "c", "x"), Ok(None));
        let write = |a: &str| {
            std::fs::write(
                dir.join("config.yaml"),
                format!("k9s:\n  proxy:\n    address: {a}\n"),
            )
            .unwrap();
        };
        write("http://10.0.0.1:3128");
        let got = proxy_url(d.path(), "c", "x").unwrap().unwrap();
        assert_eq!(got.port_u16(), Some(3128));
        write("user:hunter2@nowhere");
        let err = proxy_url(d.path(), "c", "x").unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
    }
}
