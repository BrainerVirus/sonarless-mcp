//! The HTTP client every module uses: the system's certificate store, as many
//! kept connections as one server needs, statuses returned instead of raised.
use crate::config::env_var;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use ureq::Proxy;
use ureq::tls::{RootCerts, TlsConfig};

/// How long a request may take.
#[derive(Clone, Copy, Default)]
pub struct Limits {
    /// The whole request, body included.
    pub total: Option<Duration>,
    /// Not following redirects returns them as they are.
    pub follow_redirects: bool,
}

/// An agent for `url`'s server with these limits, sonarless-mcp's user agent and
/// the proxy the environment names for it.
pub fn agent_for(url: &str, limits: Limits) -> ureq::Agent {
    static PROVIDER: LazyLock<Arc<rustls::crypto::CryptoProvider>> =
        LazyLock::new(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(PROVIDER.clone())
        .build();
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(tls)
        .proxy(proxy_for(url, env_var).and_then(|p| usable(&p)))
        .timeout_global(limits.total)
        .timeout_connect(Some(Duration::from_secs(30)))
        .input_buffer_size(16 << 10)
        .output_buffer_size(16 << 10)
        .user_agent(format!("sonarless-mcp/{}", crate::version()));
    let config = if limits.follow_redirects {
        config
    } else {
        config.max_redirects(0).max_redirects_will_error(false)
    };
    config.build().into()
}

/// The proxy at `address`. An address that is none fails every request, with a
/// name that says why: going around the proxy would not be what was asked.
fn usable(address: &str) -> Option<Proxy> {
    Proxy::new(address)
        .or_else(|_| Proxy::new("http://the-proxy-setting-in-the-environment-is.invalid:1"))
        .ok()
}

/// An agent for `url`'s server whose requests take at most `total`.
pub fn within(url: &str, total: Duration) -> ureq::Agent {
    let limits = Limits {
        total: Some(total),
        follow_redirects: true,
    };
    agent_for(url, limits)
}

/// The proxy for `url`, by the rules of Go's http.ProxyFromEnvironment, which
/// ureq's own differ from: HTTP_PROXY only for http, HTTPS_PROXY only for https,
/// never for this machine (the local SonarQube), and NO_PROXY with subdomains,
/// ports and address ranges.
fn proxy_for(url: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let either = |name: &str| env(name).or_else(|| env(&name.to_lowercase()));
    let (scheme, rest) = url.split_once("://")?;
    let (proxy, default_port) = match scheme {
        "http" => (either("HTTP_PROXY")?, "80"),
        "https" => (either("HTTPS_PROXY")?, "443"),
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let (host, port) = match authority.strip_prefix('[').and_then(|a| a.split_once(']')) {
        Some((host, port)) => (host, port.strip_prefix(':').unwrap_or(default_port)),
        None => authority.split_once(':').unwrap_or((authority, default_port)),
    };
    let host = host.trim_end_matches('.').to_lowercase();
    let ip = host.parse::<IpAddr>().ok();
    if host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return None;
    }
    let excluded = either("NO_PROXY").unwrap_or_default();
    let bypass = |entry: &str| {
        let entry = entry.trim().to_lowercase();
        if entry == "*" {
            return true;
        }
        if let Some((net, bits)) = entry.split_once('/') {
            return ip.is_some_and(|ip| in_range(ip, net, bits));
        }
        let (name, only_port) = match entry.rsplit_once(':') {
            Some((name, port)) if !name.contains(':') || name.ends_with(']') => (name, Some(port)),
            _ => (entry.as_str(), None),
        };
        let name = name.trim_matches(['[', ']']);
        if name.is_empty() || only_port.is_some_and(|p| p != port) {
            return false;
        }
        if let Ok(address) = name.parse::<IpAddr>() {
            return ip == Some(address);
        }
        // "example.com" also means its subdomains; ".example.com" and
        // "*.example.com" mean only those.
        let domain = name.strip_prefix('*').unwrap_or(name);
        host == domain
            || host
                .strip_suffix(domain.trim_start_matches('.'))
                .is_some_and(|h| h.ends_with('.'))
    };
    if excluded.split(',').any(bypass) {
        return None;
    }
    Some(if proxy.contains("://") {
        proxy
    } else {
        format!("http://{proxy}")
    })
}

/// Whether `ip` is in the address range `net`/`bits`.
fn in_range(ip: IpAddr, net: &str, bits: &str) -> bool {
    let (Ok(net), Ok(bits)) = (net.parse::<IpAddr>(), bits.parse::<u32>()) else {
        return false;
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if bits <= 32 => {
            (a.to_bits() ^ b.to_bits()).checked_shr(32 - bits).unwrap_or(0) == 0
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if bits <= 128 => {
            (a.to_bits() ^ b.to_bits()).checked_shr(128 - bits).unwrap_or(0) == 0
        }
        _ => false,
    }
}

/// Parameters as Go's url.Values.Encode writes them: sorted by name, escaped.
pub fn encode(params: &[(&str, &str)]) -> String {
    let mut sorted = params.to_vec();
    sorted.sort_by_key(|(name, _)| *name);
    let pairs: Vec<_> = sorted
        .iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect();
    pairs.join("&")
}

/// Go's url.QueryEscape.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped(&mut out, s);
    out
}

/// Appends `escape(s)` to `out`.
pub fn push_escaped(out: &mut String, s: &str) {
    use std::fmt::Write;
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => write!(out, "%{b:02X}").expect("writing to a String"),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn proxies_follow_gos_rules() {
        let proxy = |url: &str, no_proxy: &str| {
            super::proxy_for(url, |name| match name {
                "HTTP_PROXY" => Some("web:3128".into()),
                "https_proxy" => Some("socks5://tls:1080".into()),
                "NO_PROXY" => Some(no_proxy.into()).filter(|v: &String| !v.is_empty()),
                _ => None,
            })
        };
        let (web, tls) = (Some("http://web:3128".into()), Some("socks5://tls:1080".to_owned()));
        for (url, no_proxy, want) in [
            ("http://sonar.corp:9000/api", "", web.clone()),
            ("https://sonar.corp", "", tls.clone()),
            ("http://localhost:9234/api", "", None),
            ("http://127.0.0.1:9233", "", None),
            ("http://[::1]:9233", "", None),
            ("http://sonar.corp", "corp", None),
            ("http://sonar.corp", "other, sonar.corp", None),
            ("http://corp", ".corp", web.clone()),
            ("http://a.corp", "*.corp", None),
            ("http://notcorp", "corp", web.clone()),
            ("http://10.51.133.68:9000", "10.0.0.0/8", None),
            ("http://11.0.0.1", "10.0.0.0/8", web.clone()),
            ("http://sonar.corp:9000", "sonar.corp:9000", None),
            ("http://sonar.corp:9001", "sonar.corp:9000", web),
            ("https://sonar.corp", "*", None),
        ] {
            assert_eq!(proxy(url, no_proxy), want, "{url} with NO_PROXY={no_proxy:?}");
        }
        assert_eq!(super::proxy_for("http://sonar.corp", |_| None), None);
    }

    #[test]
    fn parameters_are_sorted_and_escaped() {
        assert_eq!(super::encode(&[("q", "a b&ü"), ("p", "1")]), "p=1&q=a+b%26%C3%BC");
    }
}
