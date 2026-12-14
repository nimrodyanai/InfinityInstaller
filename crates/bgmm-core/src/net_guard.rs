//! HTTPS-only fetch policy and SSRF hardening for outbound HTTP(S).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::Duration;

use crate::error::{BgmmError, Result};

/// Max redirects when probing / downloading (each hop re-validated).
pub const MAX_REDIRECTS: u32 = 3;

/// Absolute ceiling for a single download when `size_bytes` is absent (2 GiB).
pub const GLOBAL_DOWNLOAD_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Soft slack above catalog `size_bytes` while streaming (1 MiB or 1%, whichever larger).
pub fn stream_size_cap(expected: Option<u64>) -> u64 {
    match expected {
        Some(n) if n > 0 => {
            let pct = n.saturating_add(n / 100);
            let slack = n.saturating_add(1024 * 1024);
            pct.max(slack).min(GLOBAL_DOWNLOAD_MAX_BYTES)
        }
        _ => GLOBAL_DOWNLOAD_MAX_BYTES,
    }
}

/// Require `https:` scheme; reject cleartext and exotic schemes.
pub fn require_https_url(url: &str) -> Result<()> {
    let lower = url.trim().to_ascii_lowercase();
    if !lower.starts_with("https://") {
        return Err(BgmmError::msg(format!(
            "refusing non-HTTPS URL (https required): {url}"
        )));
    }
    Ok(())
}

fn host_of_https(url: &str) -> Result<String> {
    require_https_url(url)?;
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("HTTPS://"))
        .ok_or_else(|| BgmmError::msg(format!("invalid HTTPS URL: {url}")))?;
    let host_port = rest.split('/').next().unwrap_or("").split('?').next().unwrap_or("");
    if host_port.is_empty() {
        return Err(BgmmError::msg(format!("HTTPS URL missing host: {url}")));
    }
    // Strip userinfo if present.
    let host_port = host_port.rsplit('@').next().unwrap_or(host_port);
    let host = if host_port.starts_with('[') {
        // IPv6 literal [::1]:443
        let end = host_port
            .find(']')
            .ok_or_else(|| BgmmError::msg(format!("malformed IPv6 host in URL: {url}")))?;
        &host_port[1..end]
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    if host.is_empty() {
        return Err(BgmmError::msg(format!("HTTPS URL missing host: {url}")));
    }
    Ok(host.to_ascii_lowercase())
}

/// True for loopback, private, link-local, and cloud metadata ranges.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
    {
        return true;
    }
    let octets = ip.octets();
    // CGNAT 100.64.0.0/10
    if octets[0] == 100 && (octets[1] & 0xc0) == 64 {
        return true;
    }
    // IETF protocol assignments 192.0.0.0/24 (includes some special-use)
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
        return true;
    }
    // TEST-NET / documentation
    if octets[0] == 192 && octets[1] == 0 && octets[2] == 2 {
        return true;
    }
    if octets[0] == 198 && (octets[1] == 51) && octets[2] == 100 {
        return true;
    }
    if octets[0] == 203 && octets[1] == 0 && octets[2] == 113 {
        return true;
    }
    // Multicast / reserved
    if octets[0] >= 224 {
        return true;
    }
    // AWS/GCP/Azure metadata commonly 169.254.169.254 (already link-local) — covered.
    false
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    // Unique local fc00::/7
    let octets = ip.octets();
    if (octets[0] & 0xfe) == 0xfc {
        return true;
    }
    // Link-local fe80::/10
    if octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80 {
        return true;
    }
    // IPv4-mapped
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_v4(v4);
    }
    // Multicast
    if octets[0] == 0xff {
        return true;
    }
    false
}

/// Resolve host and refuse if any address is private / link-local / metadata-like.
pub fn assert_public_https_destination(url: &str) -> Result<()> {
    let host = host_of_https(url)?;
    // Literal IP in host
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(BgmmError::msg(format!(
                "refusing HTTPS URL with blocked IP literal {ip}: {url}"
            )));
        }
        return Ok(());
    }
    let addrs = (host.as_str(), 443u16)
        .to_socket_addrs()
        .map_err(|e| BgmmError::msg(format!("DNS resolve failed for {host}: {e}")))?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_blocked_ip(addr.ip()) {
            return Err(BgmmError::msg(format!(
                "refusing HTTPS URL resolving to blocked IP {} ({host}): {url}",
                addr.ip()
            )));
        }
    }
    if !saw_any {
        return Err(BgmmError::msg(format!(
            "DNS resolve returned no addresses for {host}"
        )));
    }
    Ok(())
}

/// Validate URL policy before a network call (scheme + resolve + IP blocklist).
pub fn preflight_https_url(url: &str) -> Result<()> {
    assert_public_https_destination(url)
}

pub fn http_agent(timeout_ms: u64, max_redirects: u32) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(timeout_ms))
        .timeout_read(Duration::from_millis(timeout_ms))
        .redirects(max_redirects)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_required() {
        assert!(require_https_url("https://example.com/a.zip").is_ok());
        assert!(require_https_url("http://example.com/a.zip").is_err());
        assert!(require_https_url("file:///etc/passwd").is_err());
        assert!(require_https_url("ftp://example.com/a").is_err());
    }

    #[test]
    fn blocks_private_and_metadata_ips() {
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap()));
        assert!(is_blocked_ip("10.0.0.1".parse().unwrap()));
        assert!(is_blocked_ip("192.168.1.1".parse().unwrap()));
        assert!(is_blocked_ip("172.16.5.5".parse().unwrap()));
        assert!(is_blocked_ip("169.254.169.254".parse().unwrap()));
        assert!(is_blocked_ip("100.64.1.1".parse().unwrap()));
        assert!(is_blocked_ip("::1".parse().unwrap()));
        assert!(is_blocked_ip("fe80::1".parse().unwrap()));
        assert!(is_blocked_ip("fc00::1".parse().unwrap()));
        assert!(!is_blocked_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_blocked_ip("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn rejects_https_ip_literals_private() {
        assert!(preflight_https_url("https://127.0.0.1/x").is_err());
        assert!(preflight_https_url("https://169.254.169.254/latest").is_err());
        assert!(preflight_https_url("https://192.168.0.1/a").is_err());
    }

    #[test]
    fn stream_cap_uses_expected_or_global() {
        assert_eq!(stream_size_cap(None), GLOBAL_DOWNLOAD_MAX_BYTES);
        let capped = stream_size_cap(Some(1000));
        assert!(capped >= 1000 + 1024 * 1024);
        assert!(capped <= GLOBAL_DOWNLOAD_MAX_BYTES);
    }
}
