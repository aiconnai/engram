//! Shared `reqwest` client construction that preserves `HTTP_PROXY`, `HTTPS_PROXY`,
//! and `ALL_PROXY` for external endpoints while excluding kernel loopback
//! (`127.0.0.1`, `localhost`, `::1`, `[::1]`) when `NO_PROXY` is unset, plus
//! centralized outbound destination & connection-time DNS SSRF validation.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{EngramError, Result};

const LOOPBACK_NO_PROXY: &str = "127.0.0.1,localhost,::1,[::1]";
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Outbound network destination policy enforced both at URL-validation time
/// and at actual connection time via [`ValidatedDnsResolver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DestinationPolicy {
    /// Public internet hosts only (blocks loopback, private RFC1918, ULA, CGNAT,
    /// link-local/metadata, documentation, benchmark, unspecified, broadcast, multicast,
    /// including IPv4-mapped, IPv4-compatible, and NAT64 IPv6 encodings).
    #[cfg(any(feature = "langfuse", test))]
    PublicOnly,
    /// Permits local/loopback backends (e.g. local LLM Council) while still blocking
    /// cloud metadata, link-local, unspecified, broadcast, and multicast addresses
    /// (including IPv4-mapped, IPv4-compatible, and NAT64 IPv6 encodings).
    AllowLocalBlockMetadata,
}

impl DestinationPolicy {
    pub(crate) fn is_blocked_ip(self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => is_blocked_ipv4(v4, self),
            IpAddr::V6(v6) => is_blocked_ipv6(v6, self),
        }
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr, policy: DestinationPolicy) -> bool {
    let octets = ip.octets();
    let always_blocked = ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || octets[0] == 0;

    match policy {
        DestinationPolicy::AllowLocalBlockMetadata => always_blocked,
        #[cfg(any(feature = "langfuse", test))]
        DestinationPolicy::PublicOnly => {
            always_blocked
                || ip.is_loopback()
                || ip.is_private()
                || ip.is_documentation()
                || octets[0] >= 240
                // CGNAT 100.64.0.0/10
                || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
                // Benchmarking 198.18.0.0/15
                || (octets[0] == 198 && (octets[1] & 0b1111_1110) == 18)
        }
    }
}

fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    let segs = ip.segments();
    // Deprecated IPv4-compatible IPv6 (::a.b.c.d, excluding :: and ::1)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && (segs[6] != 0 || segs[7] > 1) {
        return Some(Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        ));
    }
    // Well-known NAT64 prefix 64:ff9b::/96
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0] {
        return Some(Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        ));
    }
    None
}

fn is_blocked_ipv6(ip: Ipv6Addr, policy: DestinationPolicy) -> bool {
    if let Some(v4) = embedded_ipv4(ip) {
        return is_blocked_ipv4(v4, policy);
    }
    let segs = ip.segments();
    // AWS IMDSv2 IPv6 address fd00:ec2::254
    let is_aws_imds_v6 = segs == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254];
    let always_blocked = ip.is_unspecified()
        || ip.is_multicast()
        // Link-local unicast fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
        || is_aws_imds_v6;

    match policy {
        DestinationPolicy::AllowLocalBlockMetadata => always_blocked,
        #[cfg(any(feature = "langfuse", test))]
        DestinationPolicy::PublicOnly => {
            always_blocked
                || ip.is_loopback()
                // Unique local address fc00::/7
                || (segs[0] & 0xfe00) == 0xfc00
                // Deprecated site-local fec0::/10
                || (segs[0] & 0xffc0) == 0xfec0
        }
    }
}

/// Validate an outbound base URL against `policy` before any client request is issued.
pub(crate) fn validate_outbound_url(
    raw: &str,
    policy: DestinationPolicy,
    allow_http: bool,
    label: &str,
) -> Result<reqwest::Url> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| EngramError::InvalidInput(format!("{label} is not a valid URL: {e}")))?;

    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => {
            return Err(EngramError::InvalidInput(format!(
                "{label} must use https:// scheme"
            )));
        }
        scheme => {
            return Err(EngramError::InvalidInput(format!(
                "{label} scheme '{scheme}' is not allowed; must use {}",
                if allow_http {
                    "http:// or https://"
                } else {
                    "https://"
                }
            )));
        }
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(EngramError::InvalidInput(format!(
            "{label} must not contain embedded credentials"
        )));
    }

    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(EngramError::InvalidInput(format!(
            "{label} must not contain query parameters or fragments"
        )));
    }

    let Some(host_str) = parsed.host_str() else {
        return Err(EngramError::InvalidInput(format!(
            "{label} must specify a valid host"
        )));
    };

    let stripped = host_str
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');

    if let Ok(ip) = stripped.parse::<IpAddr>() {
        if policy.is_blocked_ip(ip) {
            return Err(EngramError::InvalidInput(format!(
                "{label} must not target blocked IP address: {ip}"
            )));
        }
        return Ok(parsed);
    }

    let normalized = stripped.to_ascii_lowercase();
    let always_blocked_host = normalized.is_empty()
        || normalized == "metadata"
        || normalized == "instance-data"
        || normalized == "metadata.google.internal"
        || normalized.ends_with(".metadata.internal");

    let public_only_blocked_host = match policy {
        DestinationPolicy::AllowLocalBlockMetadata => false,
        #[cfg(any(feature = "langfuse", test))]
        DestinationPolicy::PublicOnly => {
            normalized == "localhost"
                || normalized.ends_with(".localhost")
                || normalized.ends_with(".local")
                || normalized.ends_with(".internal")
        }
    };

    if always_blocked_host || public_only_blocked_host {
        return Err(EngramError::InvalidInput(format!(
            "{label} must not target blocked or internal hostname: {host_str}"
        )));
    }

    Ok(parsed)
}

/// Connection-time DNS resolver that enforces [`DestinationPolicy`] on every
/// resolved IP address before `reqwest` opens a TCP connection (prevents DNS rebinding).
struct ValidatedDnsResolver {
    policy: DestinationPolicy,
}

impl ValidatedDnsResolver {
    fn new(policy: DestinationPolicy) -> Self {
        Self { policy }
    }
}

impl reqwest::dns::Resolve for ValidatedDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let policy = self.policy;
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();

            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("DNS resolution returned no addresses for {host}"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            // Fail closed if ANY resolved record targets a disallowed address.
            for addr in &addrs {
                if policy.is_blocked_ip(addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "Refusing connection to {host}: resolved to blocked address {}",
                            addr.ip()
                        ),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }

            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// Configure `builder` so external hosts use environment proxies (`HTTP_PROXY`,
/// `HTTPS_PROXY`, `ALL_PROXY`) while loopback addresses never route through an
/// external HTTP proxy, and apply bounded default connect/request timeouts.
pub(crate) fn loopback_safe_builder() -> reqwest::ClientBuilder {
    let existing_no_proxy = env_non_empty(&["NO_PROXY", "no_proxy"]);
    let combined_no_proxy = match existing_no_proxy {
        Some(existing) => format!("{LOOPBACK_NO_PROXY},{existing}"),
        None => LOOPBACK_NO_PROXY.to_string(),
    };
    let no_proxy = reqwest::NoProxy::from_string(&combined_no_proxy);

    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .timeout(DEFAULT_REQUEST_TIMEOUT);

    if let Some(http_proxy) = env_non_empty(&["HTTP_PROXY", "http_proxy"]) {
        if let Ok(proxy) = reqwest::Proxy::http(&http_proxy) {
            builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
        }
    }
    if let Some(https_proxy) = env_non_empty(&["HTTPS_PROXY", "https_proxy"]) {
        if let Ok(proxy) = reqwest::Proxy::https(&https_proxy) {
            builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
        }
    }
    if let Some(all_proxy) = env_non_empty(&["ALL_PROXY", "all_proxy"]) {
        if let Ok(proxy) = reqwest::Proxy::all(&all_proxy) {
            builder = builder.proxy(proxy.no_proxy(no_proxy));
        }
    }

    builder
}

/// Convert a `reqwest::Error` into `EngramError::Http` while preserving the
/// pre-existing feature-profile payload contract (`reqwest::Error` under
/// `openai|multimodal|onnx-embed`, `String` otherwise).
pub(crate) fn from_reqwest_error(err: reqwest::Error) -> EngramError {
    #[cfg(any(feature = "openai", feature = "multimodal", feature = "onnx-embed"))]
    {
        EngramError::Http(err)
    }
    #[cfg(not(any(feature = "openai", feature = "multimodal", feature = "onnx-embed")))]
    {
        EngramError::Http(err.to_string())
    }
}

/// Build a fallible `reqwest::Client` enforcing direct connection-time DNS validation
/// (`no_proxy()`), `redirect::Policy::none()`, and bounded connect/request timeouts
/// without any insecure fallback or environment proxy bypass.
///
/// Environment proxies (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`) are intentionally
/// disabled here so destination routing cannot bypass [`ValidatedDnsResolver`].
pub(crate) fn try_validated_client(
    policy: DestinationPolicy,
    timeout: Option<Duration>,
) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .timeout(timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(ValidatedDnsResolver::new(policy)))
        .build()
        .map_err(from_reqwest_error)
}

/// Read an HTTP response body while enforcing a strict byte ceiling (`max_bytes`)
/// before buffering unbounded memory.
pub(crate) async fn read_response_body_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    if let Some(len) = response.content_length() {
        if len > max_bytes as u64 {
            return Err(EngramError::InvalidInput(format!(
                "HTTP response body length ({len} bytes) exceeds maximum allowed {max_bytes} bytes"
            )));
        }
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(from_reqwest_error)? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(EngramError::InvalidInput(format!(
                "HTTP response body exceeded maximum allowed {max_bytes} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Build a `reqwest::Client` using [`loopback_safe_builder`] without ever
/// falling back to a timeout-less `reqwest::Client::new()` (Invariant #24).
///
/// Only for internal embedding/media clients that do not require an SSRF policy;
/// security-sensitive integrations must use [`try_validated_client`].
pub(crate) fn try_loopback_safe_client() -> crate::error::Result<reqwest::Client> {
    loopback_safe_builder()
        .build()
        .or_else(|_| {
            reqwest::Client::builder()
                .no_proxy()
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(DEFAULT_REQUEST_TIMEOUT)
                .build()
        })
        .map_err(|e| {
            crate::error::EngramError::Internal(format!(
                "Failed to build timeout-bounded HTTP client: {e}"
            ))
        })
}

fn env_non_empty(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::dns::Resolve;
    use std::str::FromStr;

    #[tokio::test]
    async fn validated_dns_resolver_blocks_localhost_for_public_only_and_allows_for_local() {
        let public = ValidatedDnsResolver::new(DestinationPolicy::PublicOnly);
        let name = reqwest::dns::Name::from_str("localhost").expect("valid DNS name");
        let res = public.resolve(name).await;
        assert!(
            res.is_err(),
            "PublicOnly DNS resolver must reject localhost at connection time"
        );

        let local = ValidatedDnsResolver::new(DestinationPolicy::AllowLocalBlockMetadata);
        let name2 = reqwest::dns::Name::from_str("localhost").expect("valid DNS name");
        let addrs: Vec<SocketAddr> = local
            .resolve(name2)
            .await
            .expect("AllowLocalBlockMetadata must allow localhost")
            .collect();
        assert!(!addrs.is_empty());
        assert!(addrs.iter().all(|a| a.ip().is_loopback()));
    }

    #[test]
    fn embedded_ipv6_metadata_variants_blocked_under_both_policies() {
        for raw in [
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[::169.254.169.254]/latest/meta-data",
            "http://[64:ff9b::169.254.169.254]/latest/meta-data",
            "http://[fe80::1]/",
            "http://[fd00:ec2::254]/latest/meta-data",
            "http://2852039166/latest/meta-data",
        ] {
            assert!(
                validate_outbound_url(raw, DestinationPolicy::AllowLocalBlockMetadata, true, "url")
                    .is_err(),
                "AllowLocalBlockMetadata must block {raw}"
            );
            assert!(
                validate_outbound_url(raw, DestinationPolicy::PublicOnly, true, "url").is_err(),
                "PublicOnly must block {raw}"
            );
        }
    }

    #[tokio::test]
    async fn validated_client_blocks_redirects_and_bounds_response_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            // Serve 2 requests: 1st returns 302 redirect, 2nd returns 4 KiB payload.
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let resp = if idx == 0 {
                    "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n"
                        .to_string()
                } else {
                    let body = "x".repeat(4096);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                sock.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let client = try_validated_client(
            DestinationPolicy::AllowLocalBlockMetadata,
            Some(Duration::from_secs(5)),
        )
        .expect("build validated client");

        // 1. Redirect must NOT be followed — status stays 302.
        let r1 = client
            .get(format!("http://{addr}/redir"))
            .send()
            .await
            .expect("send redir");
        assert_eq!(r1.status(), reqwest::StatusCode::FOUND);

        // 2. Oversized body (> 1024 bytes) must be rejected by read_response_body_bounded.
        let r2 = client
            .get(format!("http://{addr}/big"))
            .send()
            .await
            .expect("send big");
        let err = read_response_body_bounded(r2, 1024)
            .await
            .expect_err("body > 1024 bytes must be rejected");
        assert!(matches!(err, EngramError::InvalidInput(_)));

        // 3. PublicOnly client refuses connecting to localhost directly even when
        //    HTTP_PROXY / ALL_PROXY point at a live local proxy listener.
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        let proxy_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let proxy_hits_task = std::sync::Arc::clone(&proxy_hits);
        let proxy_task = tokio::spawn(async move {
            if let Ok((_sock, _)) = proxy_listener.accept().await {
                proxy_hits_task.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });

        static PROXY_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let public_client = {
            let _env_guard = PROXY_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev_http = std::env::var_os("HTTP_PROXY");
            let prev_all = std::env::var_os("ALL_PROXY");
            let proxy_url = format!("http://{proxy_addr}");
            std::env::set_var("HTTP_PROXY", &proxy_url);
            std::env::set_var("ALL_PROXY", &proxy_url);
            let client =
                try_validated_client(DestinationPolicy::PublicOnly, Some(Duration::from_secs(5)))
                    .expect("build public client");
            match prev_http {
                Some(v) => std::env::set_var("HTTP_PROXY", v),
                None => std::env::remove_var("HTTP_PROXY"),
            }
            match prev_all {
                Some(v) => std::env::set_var("ALL_PROXY", v),
                None => std::env::remove_var("ALL_PROXY"),
            }
            client
        };
        let blocked_local = public_client
            .get(format!("http://localhost:{}/blocked", addr.port()))
            .send()
            .await;
        assert!(
            blocked_local.is_err(),
            "PublicOnly validated client must refuse localhost even with HTTP_PROXY/ALL_PROXY set"
        );
        // Also test a controlled non-loopback hostname (RFC 2606 `.invalid`): if `.no_proxy()`
        // were accidentally replaced by `loopback_safe_builder()`, reqwest would connect to
        // `proxy_addr` and increment `proxy_hits`.
        let blocked_remote = public_client
            .get("http://nonexistent.invalid/proxy-bypass-probe")
            .send()
            .await;
        assert!(
            blocked_remote.is_err(),
            "nonexistent.invalid must fail direct resolution rather than connecting to HTTP_PROXY"
        );
        proxy_task.abort();
        assert_eq!(
            proxy_hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "try_validated_client must never route loopback or non-loopback hosts through ambient environment proxies"
        );

        server.await.expect("server join");
    }
}
