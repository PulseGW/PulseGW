//! Shared URL / host safety checks (SSRF guards for OIDC/JWKS fetches).

use std::net::IpAddr;

/// Returns true for loopback, link-local, and RFC1918 hosts (and cloud metadata DNS).
pub fn is_blocked_ssrf_host(host: &str) -> bool {
    let host = host.trim().trim_matches(|c| c == '[' || c == ']');
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower == "metadata"
        || lower == "metadata.google.internal"
        || lower.ends_with(".metadata.google.internal")
    {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.octets()[0] == 169 && v4.octets()[1] == 254
            }
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unicast_link_local(),
        };
    }
    false
}

/// Extract host from an http(s) URL (no full URL parser dependency).
pub fn http_url_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    // host:port or [ipv6]:port
    if let Some(host) = authority.strip_prefix('[') {
        return host.split(']').next();
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// Reject non-HTTPS and private/link-local discovery/JWKS targets unless
/// `PULSEGW_ALLOW_PRIVATE_OIDC=1` is set (lab only).
pub fn assert_safe_oidc_url(url: &str, what: &str) -> Result<(), String> {
    let url = url.trim();
    if !url.starts_with("https://") {
        return Err(format!("{what} must use https://"));
    }
    let allow_private = std::env::var("PULSEGW_ALLOW_PRIVATE_OIDC")
        .ok()
        .as_deref()
        == Some("1");
    let host = http_url_host(url).ok_or_else(|| format!("{what} has invalid host"))?;
    if !allow_private && is_blocked_ssrf_host(host) {
        return Err(format!(
            "{what} host `{host}` is private/link-local; set PULSEGW_ALLOW_PRIVATE_OIDC=1 only for lab"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_metadata_and_rfc1918() {
        assert!(is_blocked_ssrf_host("169.254.169.254"));
        assert!(is_blocked_ssrf_host("10.0.0.1"));
        assert!(is_blocked_ssrf_host("192.168.1.1"));
        assert!(is_blocked_ssrf_host("localhost"));
        assert!(!is_blocked_ssrf_host("idp.example.com"));
    }

    #[test]
    fn requires_https() {
        assert!(assert_safe_oidc_url("http://idp.example/.well-known/openid-configuration", "x").is_err());
        assert!(assert_safe_oidc_url("https://idp.example/.well-known/openid-configuration", "x").is_ok());
    }
}
