//! HTTPS-only fetch policy and SSRF hardening for outbound HTTP(S).

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::Duration;

use crate::error::{BgmmError, Result};

/// Max redirects when probing / downloading. Each hop is re-validated
/// (`preflight_https_url`) — automatic ureq redirect following is disabled.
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

/// Agent with **no** automatic redirects — callers must use [`follow_https`] /
/// [`https_get`] / [`https_head`] so every hop is policy-checked.
pub fn http_agent(timeout_ms: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(timeout_ms))
        .timeout_read(Duration::from_millis(timeout_ms))
        .redirects(0)
        .build()
}

/// Resolve a `Location` header against `base` into an absolute `https://` URL
/// and run [`preflight_https_url`] on the result.
pub fn resolve_redirect_url(base: &str, location: &str) -> Result<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err(BgmmError::msg(format!(
            "redirect from {base} had empty Location"
        )));
    }
    let lower = loc.to_ascii_lowercase();
    if lower.starts_with("https://") {
        preflight_https_url(loc)?;
        return Ok(loc.to_string());
    }
    if lower.starts_with("http://") {
        return Err(BgmmError::msg(format!(
            "refusing cleartext redirect from {base} → {loc}"
        )));
    }
    if loc.contains("://") {
        return Err(BgmmError::msg(format!(
            "refusing non-HTTPS redirect scheme from {base} → {loc}"
        )));
    }
    // Protocol-relative: //host/path → https://host/path
    if let Some(rest) = loc.strip_prefix("//") {
        let abs = format!("https://{rest}");
        preflight_https_url(&abs)?;
        return Ok(abs);
    }

    let base = base.trim();
    require_https_url(base)?;
    let after_scheme = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("HTTPS://"))
        .ok_or_else(|| BgmmError::msg(format!("invalid HTTPS base URL: {base}")))?;
    let slash = after_scheme.find('/').unwrap_or(after_scheme.len());
    let origin = format!("https://{}", &after_scheme[..slash]);
    let base_path = if slash < after_scheme.len() {
        &after_scheme[slash..]
    } else {
        "/"
    };

    let abs = if loc.starts_with('/') {
        format!("{origin}{loc}")
    } else {
        // Relative to the last path segment's directory.
        let dir = match base_path.rfind('/') {
            Some(i) => &base_path[..=i],
            None => "/",
        };
        format!("{origin}{dir}{loc}")
    };
    preflight_https_url(&abs)?;
    Ok(abs)
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn apply_headers<'a>(
    mut req: ureq::Request,
    headers: &[(&str, &str)],
) -> ureq::Request {
    for (k, v) in headers {
        req = req.set(k, v);
    }
    req
}

/// Perform GET/HEAD with manual redirect following and per-hop SSRF policy.
///
/// Returns the final non-redirect response (including 4xx/5xx transported as
/// `ureq::Error::Status` — same as a direct ureq call).
pub fn follow_https(
    method: &str,
    url: &str,
    timeout_ms: u64,
    headers: &[(&str, &str)],
) -> std::result::Result<ureq::Response, ureq::Error> {
    let agent = http_agent(timeout_ms);
    let mut current = url.to_string();
    let mut hops: u32 = 0;
    loop {
        if let Err(e) = preflight_https_url(&current) {
            return Err(ureq::Error::from(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                e.to_string(),
            )));
        }
        let req = match method {
            "HEAD" => apply_headers(agent.head(&current), headers),
            _ => apply_headers(agent.get(&current), headers),
        };
        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                if is_redirect_status(status) {
                    if hops >= MAX_REDIRECTS {
                        return Err(ureq::Error::from(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "too many HTTPS redirects (>{MAX_REDIRECTS}) starting at {url}"
                            ),
                        )));
                    }
                    let loc = resp
                        .header("Location")
                        .ok_or_else(|| {
                            ureq::Error::from(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("redirect {status} from {current} missing Location"),
                            ))
                        })?
                        .to_string();
                    // Drain body so the connection can be reused cleanly.
                    let mut reader = resp.into_reader();
                    let mut sink = [0u8; 1024];
                    while reader.read(&mut sink).unwrap_or(0) > 0 {}
                    current = resolve_redirect_url(&current, &loc).map_err(|e| {
                        ureq::Error::from(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            e.to_string(),
                        ))
                    })?;
                    hops += 1;
                    continue;
                }
                return Ok(resp);
            }
            Err(ureq::Error::Status(code, resp)) if is_redirect_status(code) => {
                // Some ureq paths surface 3xx as Status errors when redirects=0.
                if hops >= MAX_REDIRECTS {
                    return Err(ureq::Error::from(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("too many HTTPS redirects (>{MAX_REDIRECTS}) starting at {url}"),
                    )));
                }
                let loc = resp
                    .header("Location")
                    .ok_or_else(|| {
                        ureq::Error::from(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("redirect {code} from {current} missing Location"),
                        ))
                    })?
                    .to_string();
                current = resolve_redirect_url(&current, &loc).map_err(|e| {
                    ureq::Error::from(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        e.to_string(),
                    ))
                })?;
                hops += 1;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn https_get(
    url: &str,
    timeout_ms: u64,
    headers: &[(&str, &str)],
) -> std::result::Result<ureq::Response, ureq::Error> {
    follow_https("GET", url, timeout_ms, headers)
}

pub fn https_head(
    url: &str,
    timeout_ms: u64,
    headers: &[(&str, &str)],
) -> std::result::Result<ureq::Response, ureq::Error> {
    follow_https("HEAD", url, timeout_ms, headers)
}

/// Largest MediaFire file page read while looking for the download link.
const MEDIAFIRE_PAGE_MAX_BYTES: u64 = 1024 * 1024;

/// File key of a MediaFire file page (`https://www.mediafire.com/file/<key>/…`), or
/// `None` for every other URL.
fn mediafire_file_key(url: &str) -> Option<&str> {
    if host_of_https(url).ok()?.as_str() != "www.mediafire.com" {
        return None;
    }
    let mut parts = url.trim().split('/').skip(3);
    if !matches!(parts.next(), Some("file" | "download")) {
        return None;
    }
    parts
        .next()
        .filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The download link on a MediaFire file page: HTTPS, on a `download<n>.mediafire.com`
/// host, and for the same file key as the page.
fn mediafire_link_in_page(html: &str, key: &str) -> Option<String> {
    let segment = format!("/{key}/");
    html.split(['"', '\''])
        .find(|s| {
            s.contains(&segment)
                && host_of_https(s).is_ok_and(|host| {
                    host.strip_suffix(".mediafire.com")
                        .and_then(|h| h.strip_prefix("download"))
                        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                })
        })
        .map(str::to_string)
}

/// MediaFire gives out a new download link on every visit, so the catalog pins the
/// file page and the link is read from it right before the download. Other URLs are
/// returned unchanged. The catalog SHA-256 still decides whether the file is accepted.
pub fn resolve_download_page(
    url: &str,
    timeout_ms: u64,
    headers: &[(&str, &str)],
) -> Result<String> {
    let Some(key) = mediafire_file_key(url) else {
        return Ok(url.to_string());
    };
    let response = https_get(url, timeout_ms, headers)
        .map_err(|e| BgmmError::msg(format!("download failed for {url}: {e}")))?;
    let mut page = Vec::new();
    response
        .into_reader()
        .take(MEDIAFIRE_PAGE_MAX_BYTES)
        .read_to_end(&mut page)
        .map_err(|e| BgmmError::msg(format!("download read failed for {url}: {e}")))?;
    mediafire_link_in_page(&String::from_utf8_lossy(&page), key).ok_or_else(|| {
        BgmmError::msg(format!(
            "download failed for {url}: no download link on the MediaFire page (the file may have been removed)"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mediafire_link_is_read_only_from_its_own_file_page() {
        let page = "https://www.mediafire.com/file/726ji7jzgomi1vq/fullplate-v2.2.zip/file";
        let key = mediafire_file_key(page).unwrap();
        assert_eq!(key, "726ji7jzgomi1vq");
        assert!(mediafire_file_key("https://example.com/file/726ji7jzgomi1vq/a.zip").is_none());
        assert!(mediafire_file_key("https://www.mediafire.com/about/").is_none());

        let good = "https://download1592.mediafire.com/tok_en-1/726ji7jzgomi1vq/fullplate-v2.2.zip";
        let html = format!(
            r#"<a href="https://www.mediafire.com/file/726ji7jzgomi1vq/x">a</a>
            <a href="https://download1.mediafire.com.evil.example/t/726ji7jzgomi1vq/x.zip">b</a>
            <a href="http://download1.mediafire.com/t/726ji7jzgomi1vq/x.zip">c</a>
            <a href="https://download1.mediafire.com/t/otherfile/x.zip">d</a>
            <a aria-label="Download file" href="{good}" id="downloadButton">e</a>"#
        );
        assert_eq!(mediafire_link_in_page(&html, key).as_deref(), Some(good));
        assert!(mediafire_link_in_page("<html>File removed</html>", key).is_none());
    }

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

    #[test]
    fn resolve_redirect_rejects_private_and_cleartext() {
        let base = "https://example.com/mods/a.zip";
        let err = resolve_redirect_url(base, "https://127.0.0.1/secret").unwrap_err();
        assert!(
            err.to_string().contains("blocked") || err.to_string().contains("refusing"),
            "{err}"
        );
        assert!(resolve_redirect_url(base, "http://example.com/x").is_err());
        assert!(resolve_redirect_url(base, "file:///etc/passwd").is_err());
        assert!(resolve_redirect_url(base, "//169.254.169.254/latest").is_err());
    }

    #[test]
    fn resolve_redirect_joins_relative_https() {
        let abs = resolve_redirect_url("https://example.com/mods/a.zip", "/dl/b.zip").unwrap();
        assert_eq!(abs, "https://example.com/dl/b.zip");
        let rel = resolve_redirect_url("https://example.com/mods/a.zip", "b.zip").unwrap();
        assert_eq!(rel, "https://example.com/mods/b.zip");
        // Public IP literal is allowed by policy (not private).
        let ip = resolve_redirect_url("https://example.com/a", "https://1.1.1.1/x").unwrap();
        assert_eq!(ip, "https://1.1.1.1/x");
    }
}
