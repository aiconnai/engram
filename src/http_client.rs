//! Shared `reqwest` client construction that preserves `HTTP_PROXY`, `HTTPS_PROXY`,
//! and `ALL_PROXY` for external endpoints while excluding kernel loopback
//! (`127.0.0.1`, `localhost`, `::1`, `[::1]`) when `NO_PROXY` is unset.

const LOOPBACK_NO_PROXY: &str = "127.0.0.1,localhost,::1,[::1]";

/// Configure `builder` so external hosts use environment proxies (`HTTP_PROXY`,
/// `HTTPS_PROXY`, `ALL_PROXY`) while loopback addresses never route through an
/// external HTTP proxy.
pub(crate) fn loopback_safe_builder() -> reqwest::ClientBuilder {
    let existing_no_proxy = env_non_empty(&["NO_PROXY", "no_proxy"]);
    let combined_no_proxy = match existing_no_proxy {
        Some(existing) => format!("{LOOPBACK_NO_PROXY},{existing}"),
        None => LOOPBACK_NO_PROXY.to_string(),
    };
    let no_proxy = reqwest::NoProxy::from_string(&combined_no_proxy);

    let mut builder = reqwest::Client::builder().no_proxy();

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

/// Build a `reqwest::Client` using [`loopback_safe_builder`].
pub(crate) fn loopback_safe_client() -> reqwest::Client {
    loopback_safe_builder()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn env_non_empty(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}
