//! Which redirect URIs may receive an authorization code: the rule a URI must pass
//! at all, and when a request's URI counts as one its client registered.

/// The longest redirect URI accepted.
pub const MAX_REDIRECT_URI_LEN: usize = 2048;

/// The hosts that name the user's own machine, the only ones plain `http` may reach.
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// OAuth 2.1 redirect-URI rule: `https` to any host, or plain `http` only to a
/// loopback host (`localhost`, `127.0.0.1`, `[::1]`). Parsed as a URI, never
/// prefix-matched; anything with userinfo, a backslash or a fragment is refused —
/// those are how a URI says one host to a naive check and another to a browser.
pub fn is_allowed_redirect(raw: &str) -> bool {
    if raw.len() > MAX_REDIRECT_URI_LEN || raw.contains(['#', '\\']) {
        return false;
    }
    let Ok(uri) = raw.parse::<axum::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    if authority.as_str().contains('@') {
        return false;
    }
    let host = authority.host();
    match uri.scheme_str() {
        Some("https") => !host.trim().is_empty(),
        Some("http") => LOOPBACK_HOSTS.contains(&host),
        _ => false,
    }
}

/// Whether `requested` is the `registered` URI: the same string, except that a
/// loopback redirect may name any port. A native app listens on whatever port the OS
/// hands it at login, so RFC 8252 §7.3 makes this a MUST for the loopback IPs, and
/// RFC 9700 §4.1.3 words the same exception for `localhost`. Either way the code
/// stays on the user's machine. The hosts are not interchangeable.
pub fn redirect_matches(registered: &str, requested: &str) -> bool {
    registered == requested
        || loopback_without_port(registered)
            .is_some_and(|uri| loopback_without_port(requested) == Some(uri))
}

/// A plain-`http` loopback URI as its host and everything after the port; `None` for
/// any other URI, or a port that isn't one.
fn loopback_without_port(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("http://")?;
    let host = LOOPBACK_HOSTS.into_iter().find(|h| rest.starts_with(h))?;
    let after_host = &rest[host.len()..];
    let tail = match after_host.strip_prefix(':') {
        Some(port) => {
            let tail = port.trim_start_matches(|c: char| c.is_ascii_digit());
            port[..port.len() - tail.len()].parse::<u16>().ok()?;
            tail
        }
        None => after_host,
    };
    // The authority must end here: `127.0.0.1.evil.example` and
    // `127.0.0.1:80@evil.example` only start like a loopback address.
    (tail.is_empty() || tail.starts_with(['/', '?'])).then_some((host, tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_rule_accepts_https_and_loopback_only() {
        for ok in [
            "https://example.com/cb",
            "https://example.com?next=/x",
            "https://example.com/cb?u=a@b",
            "http://localhost/cb",
            "http://localhost:8080/cb",
            "http://127.0.0.1/cb",
            "http://[::1]:9000/cb",
        ] {
            assert!(is_allowed_redirect(ok), "{ok}");
        }
        for bad in [
            "http://evil.com/cb",
            "http://localhost.evil.com/cb",
            "http://localhost@evil.com/cb",
            "http://localhost:1@evil.example/cb",
            "http://127.0.0.1:80@evil.com/",
            "https://x/cb#f",
            "http://localhost\\@evil.com/cb",
            "ftp://localhost/cb",
            "not a url",
            "https://",
            "https://?evil",
            "https:// /cb",
        ] {
            assert!(!is_allowed_redirect(bad), "{bad}");
        }
    }
}
