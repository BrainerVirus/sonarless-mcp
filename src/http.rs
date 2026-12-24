//! The HTTP client every module uses: the system's certificate store, as many
//! kept connections as one server needs, statuses returned instead of raised.
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig};

/// How long a request may take.
#[derive(Clone, Copy, Default)]
pub struct Limits {
    /// The whole request, body included.
    pub total: Option<Duration>,
    /// Not following redirects returns them as they are.
    pub follow_redirects: bool,
}

/// An agent with these limits and sonarless-mcp's user agent.
pub fn agent(limits: Limits) -> ureq::Agent {
    static PROVIDER: LazyLock<Arc<rustls::crypto::CryptoProvider>> = LazyLock::new(|| Arc::new(ring_provider()));
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(PROVIDER.clone())
        .build();
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(tls)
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

/// ring rather than aws-lc: it cross-compiles to every platform a release has.
/// Its only drawback, no post-quantum key exchange, is what the deprecation says.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// An agent whose requests take at most `total`.
pub fn within(total: Duration) -> ureq::Agent {
    agent(Limits {
        total: Some(total),
        follow_redirects: true,
    })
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

/// Standard base64, for basic auth.
pub fn base64(b: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in b.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            let digit = DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char;
            out.push(if i <= chunk.len() { digit } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_pads() {
        for (text, want) in [
            ("", ""),
            ("a", "YQ=="),
            ("ab", "YWI="),
            ("abc", "YWJj"),
            ("admin:admin", "YWRtaW46YWRtaW4="),
        ] {
            assert_eq!(super::base64(text.as_bytes()), want);
        }
    }

    #[test]
    fn parameters_are_sorted_and_escaped() {
        assert_eq!(super::encode(&[("q", "a b&ü"), ("p", "1")]), "p=1&q=a+b%26%C3%BC");
    }
}
