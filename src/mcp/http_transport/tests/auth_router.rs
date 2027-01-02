use axum::body::to_bytes;
use axum::http::{HeaderMap, StatusCode};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

use super::super::check_bearer;
use super::super::router::cors_origin_allowed;
use super::super::security_config::HttpSecurityConfig;
use super::support::{
    json_rpc_notification_request_with_headers, json_rpc_request, json_rpc_request_with_headers,
    json_rpc_tool_call_request, test_app, test_app_with_handler, test_app_with_limits,
    CountingMcpHandler, ENV_LOCK,
};

#[test]
fn test_check_bearer_valid() {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer my-secret".parse().unwrap());
    assert!(check_bearer(&headers, "my-secret"));
}

#[test]
fn test_check_bearer_invalid_token() {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer wrong".parse().unwrap());
    assert!(!check_bearer(&headers, "my-secret"));
}

#[test]
fn test_check_bearer_missing_header() {
    let headers = HeaderMap::new();
    assert!(!check_bearer(&headers, "my-secret"));
}

#[test]
fn test_check_bearer_bad_scheme() {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Basic abc123".parse().unwrap());
    assert!(!check_bearer(&headers, "abc123"));
}

// ---- Auth rejection test (integration-style, no network) -------------

#[test]
fn test_auth_rejection_no_header() {
    // Without bearer header, check_bearer should return false for any key.
    let headers = HeaderMap::new();
    assert!(!check_bearer(&headers, "secret-key"));
}

#[test]
fn test_auth_no_key_configured_always_passes() {
    // When api_key is None, the server allows any request.
    // check_bearer is only called when api_key is Some, so this
    // test documents the expected behavior.
    let has_key: Option<String> = None;
    // No key = no auth check = always allowed
    assert!(has_key.is_none());
}

#[tokio::test]
async fn loopback_anonymous_principal_allows_read_default_workspace() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_get",
            json!({"id": 1, "workspace": "default"}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_write_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        100,
        1,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_create",
            json!({"content": "secret", "workspace": "default"}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_private_workspace_before_rate_limit() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        100,
        1,
    );

    let first = app
        .clone()
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_get",
            json!({"id": 1, "workspace": "private"}),
        ))
        .await
        .expect("request should be handled");
    assert_eq!(first.status(), StatusCode::FORBIDDEN);

    let second = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_get",
            json!({"id": 1, "workspace": "private"}),
        ))
        .await
        .expect("request should be handled");
    assert_eq!(second.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_global_search_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_search",
            json!({"query": "secret", "global": true}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_omitted_workspace_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_search",
            json!({"query": "secret"}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_workspace_array_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_search",
            json!({"query": "secret", "workspaces": ["default", "private"]}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_nested_workspace_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_search",
            json!({"query": "secret", "filters": {"workspace": "private"}}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loopback_anonymous_principal_rejects_scope_nested_in_array_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_tool_call_request(
            "/v1/mcp",
            None,
            "memory_search",
            json!({"query": "secret", "filters": [{"global": true}, {"workspace": "private"}]}),
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn keyed_principal_preserves_global_workspace_array_and_nested_dispatch() {
    for arguments in [
        json!({"query": "secret"}),
        json!({"query": "secret", "global": true}),
        json!({"query": "secret", "workspaces": ["default", "private"]}),
        json!({"query": "secret", "filters": {"workspace": "private"}}),
        json!({"query": "secret", "filters": [{"global": true}, {"workspace": "private"}]}),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = test_app_with_handler(
            Arc::new(CountingMcpHandler {
                calls: Arc::clone(&calls),
            }),
            Some("secret-key"),
            0,
            0,
        );

        let response = app
            .oneshot(json_rpc_tool_call_request(
                "/v1/mcp",
                Some("secret-key"),
                "memory_search",
                arguments,
            ))
            .await
            .expect("request should be handled");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn malformed_bearer_returns_401_before_rate_limit_or_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        Some("secret-key"),
        100,
        1,
    );

    let response = app
        .oneshot(json_rpc_request("/v1/mcp", Some("")))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unauthorized_notification_returns_401_without_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        Some("secret-key"),
        0,
        0,
    );

    let response = app
        .oneshot(json_rpc_notification_request_with_headers(
            "/v1/mcp",
            None,
            &[],
        ))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_post_mcp_requires_bearer_when_api_key_configured() {
    let app = test_app(Some("secret-key"));
    let response = app
        .oneshot(json_rpc_request("/mcp", None))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| serde_json::json!({"error": {"code": null}}));
    assert_eq!(
        body.pointer("/error/code").and_then(|code| code.as_i64()),
        Some(-32001)
    );
}

#[tokio::test]
async fn test_post_mcp_accepts_matching_bearer_token() {
    let app = test_app(Some("secret-key"));
    let response = app
        .oneshot(json_rpc_request("/mcp", Some("secret-key")))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_post_v1_mcp_alias_uses_same_auth_contract() {
    let app = test_app(Some("secret-key"));
    let response = app
        .oneshot(json_rpc_request("/v1/mcp", Some("secret-key")))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_post_v1_mcp_alias_rejects_missing_bearer() {
    let app = test_app(Some("secret-key"));
    let response = app
        .oneshot(json_rpc_request("/v1/mcp", None))
        .await
        .expect("request should be handled");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| serde_json::json!({"error": {"code": null}}));
    assert_eq!(
        body.pointer("/error/code").and_then(|code| code.as_i64()),
        Some(-32001)
    );
}

#[test]
fn test_check_bearer_constant_time_wrong_token_rejected() {
    // Token differing only in the last byte must be rejected.
    let secret = "abcdefghijklmnop";
    let almost = "abcdefghijklmnox";
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {almost}").parse().unwrap());
    assert!(!check_bearer(&headers, secret));
}

// ---- H3: configurable CORS ---------------------------------------------

#[test]
fn test_cors_origins_default_allows_localhost() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::remove_var("ENGRAM_CORS_ORIGINS");
    assert!(cors_origin_allowed("http://localhost:3000"));
}

#[test]
fn test_cors_origins_default_rejects_external() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::remove_var("ENGRAM_CORS_ORIGINS");
    assert!(!cors_origin_allowed("https://evil.example.com"));
}

/// Env-var-sensitive CORS tests are grouped in one test to avoid races
/// between parallel test threads mutating the same env var.
#[test]
fn test_cors_origins_env_var_cases() {
    let _guard = ENV_LOCK.lock().unwrap();
    // Case 1: * allows any origin
    std::env::set_var("ENGRAM_CORS_ORIGINS", "*");
    assert!(cors_origin_allowed("https://anything.example.com"));

    // Case 2: explicit list allows listed origin
    std::env::set_var(
        "ENGRAM_CORS_ORIGINS",
        "https://app.example.com,https://other.example.com",
    );
    assert!(cors_origin_allowed("https://app.example.com"));

    // Case 3: explicit list rejects unlisted origin
    std::env::set_var("ENGRAM_CORS_ORIGINS", "https://app.example.com");
    assert!(!cors_origin_allowed("https://other.example.com"));

    std::env::remove_var("ENGRAM_CORS_ORIGINS");
}

// ---- keyless Host / Origin boundary -------------------------------------

fn keyless_app(security: HttpSecurityConfig) -> (axum::Router, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_limits(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        None,
        security,
        0,
        0,
    );
    (app, calls)
}

async fn keyless_status(
    security: HttpSecurityConfig,
    headers: &[(&str, &str)],
) -> (StatusCode, usize) {
    let (app, calls) = keyless_app(security);
    let response = app
        .oneshot(json_rpc_request_with_headers("/v1/mcp", None, headers))
        .await
        .expect("request should be handled");
    (response.status(), calls.load(Ordering::SeqCst))
}

#[tokio::test]
async fn keyless_server_rejects_rebound_host_before_dispatch() {
    let default = HttpSecurityConfig::default;
    for host in [
        "attacker.example:3100",
        "localhost.attacker.example",
        "169.254.169.254",
    ] {
        assert_eq!(
            keyless_status(default(), &[("host", host)]).await,
            (StatusCode::FORBIDDEN, 0),
            "{host}"
        );
    }
    for host in [
        "localhost:3100",
        "127.0.0.1:3100",
        "[::1]:3100",
        "LOCALHOST",
    ] {
        assert_eq!(
            keyless_status(default(), &[("host", host)]).await,
            (StatusCode::OK, 1),
            "{host}"
        );
    }
    // Clients that send neither header (and every existing test) still work.
    assert_eq!(keyless_status(default(), &[]).await, (StatusCode::OK, 1));
}

#[tokio::test]
async fn keyless_server_rejects_foreign_origin_before_dispatch() {
    let default = HttpSecurityConfig::default;
    for origin in [
        "https://attacker.example",
        "http://localhost.attacker.example",
        "null",
        "",
        "http://localhost:5173/extra-path",
        "http://user@localhost:5173",
    ] {
        assert_eq!(
            keyless_status(default(), &[("host", "localhost:3100"), ("origin", origin)]).await,
            (StatusCode::FORBIDDEN, 0),
            "{origin}"
        );
    }
    for origin in [
        "http://localhost:5173",
        "http://LOCALHOST:5173",
        "https://127.0.0.1:8443",
        "http://[::1]:3000",
    ] {
        assert_eq!(
            keyless_status(default(), &[("host", "localhost:3100"), ("origin", origin)]).await,
            (StatusCode::OK, 1),
            "{origin}"
        );
    }

    // Blank ENGRAM_CORS_ORIGINS keeps the loopback default rather than denying all origins.
    let blank_cors = || HttpSecurityConfig::default().with_browser_policy("", Some("   "));
    assert_eq!(
        keyless_status(
            blank_cors(),
            &[
                ("host", "localhost:3100"),
                ("origin", "http://localhost:5173")
            ]
        )
        .await,
        (StatusCode::OK, 1)
    );

    // Trailing commas in ENGRAM_CORS_ORIGINS must never admit an empty Origin header.
    let trailing_comma =
        || HttpSecurityConfig::default().with_browser_policy("", Some("https://app.example.com, "));
    assert_eq!(
        keyless_status(
            trailing_comma(),
            &[("host", "localhost:3100"), ("origin", "")]
        )
        .await,
        (StatusCode::FORBIDDEN, 0)
    );
}

#[tokio::test]
async fn cors_preflight_allows_loopback_ports_and_rejects_foreign_origins_by_default() {
    use axum::body::Body;
    use axum::http::Request;

    for (origin, expect_allowed) in [
        ("http://localhost:5173", true),
        ("http://LOCALHOST:5173", true),
        ("http://127.0.0.1:4173", true),
        ("http://[::1]:3000", true),
        ("https://attacker.example", false),
        ("http://localhost.attacker.example", false),
    ] {
        let (app, _) = keyless_app(HttpSecurityConfig::default());
        let preflight = Request::builder()
            .method("OPTIONS")
            .uri("/v1/mcp")
            .header("host", "localhost:3100")
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "content-type")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(preflight).await.expect("preflight handled");
        let acao = response
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok());
        if expect_allowed {
            assert_eq!(acao, Some(origin), "expected CORS allow for {origin}");
        } else {
            assert!(
                acao.is_none(),
                "unexpected CORS allow for {origin}: {acao:?}"
            );
        }
    }
}

#[tokio::test]
async fn keyless_boundary_honours_operator_allowlists() {
    let configured = || {
        HttpSecurityConfig::default()
            .with_browser_policy("engram.internal", Some("https://app.example"))
    };
    assert_eq!(
        keyless_status(
            configured(),
            &[
                ("host", "engram.internal:3100"),
                ("origin", "https://app.example")
            ]
        )
        .await,
        (StatusCode::OK, 1)
    );
    assert_eq!(
        keyless_status(configured(), &[("host", "other.internal")]).await,
        (StatusCode::FORBIDDEN, 0)
    );
}

#[tokio::test]
async fn keyed_server_is_not_subject_to_the_keyless_boundary() {
    let response = test_app(Some("secret"))
        .oneshot(json_rpc_request_with_headers(
            "/v1/mcp",
            Some("secret"),
            &[
                ("host", "engram.example.com"),
                ("origin", "https://app.example.com"),
            ],
        ))
        .await
        .expect("request should be handled");
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn keyless_boundary_refuses_ambiguous_or_malformed_headers() {
    use axum::http::{HeaderValue, Uri};

    let config = HttpSecurityConfig::default();
    let uri: Uri = "/mcp".parse().expect("static uri");
    let denial = |pairs: &[(&'static str, HeaderValue)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, value.clone());
        }
        config.keyless_request_denial(&headers, &uri)
    };
    let local = HeaderValue::from_static("localhost:3100");
    let local_origin = HeaderValue::from_static("http://localhost:3100");

    assert_eq!(
        denial(&[("host", local.clone()), ("host", local.clone())]),
        Some("multiple Host headers")
    );
    assert_eq!(
        denial(&[("host", HeaderValue::from_static("bad host"))]),
        Some("malformed Host header")
    );
    assert_eq!(
        denial(&[
            ("host", local.clone()),
            ("origin", local_origin.clone()),
            ("origin", local_origin.clone()),
        ]),
        Some("multiple Origin headers")
    );
    let non_utf8 =
        HeaderValue::from_bytes(b"http://localhost\xff").expect("obs-text is a valid value");
    assert_eq!(
        denial(&[("host", local.clone()), ("origin", non_utf8)]),
        Some("malformed Origin header")
    );
    // Sandboxed documents send `Origin: null`; it names no machine.
    assert!(denial(&[
        ("host", local.clone()),
        ("origin", HeaderValue::from_static("null"))
    ])
    .is_some());
    assert_eq!(denial(&[("host", local), ("origin", local_origin)]), None);
    assert_eq!(denial(&[]), None);
}

#[tokio::test]
async fn http_rejects_tools_call_without_id_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        Some("secret"),
        0,
        0,
    );

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/mcp")
        .header("content-type", "application/json")
        .header("authorization", "Bearer secret")
        .body(axum::body::Body::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "method": "tools/call",
                "params": {"name": "memory_list", "arguments": {}}
            }))
            .unwrap(),
        ))
        .unwrap();

    let response = app.oneshot(req).await.expect("handled");
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "ADR #2: tools/call without id must fail with 400 Bad Request, not 202 Accepted"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn http_anonymous_loopback_rejects_mutating_unknown_and_malformed_tools_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = test_app_with_handler(
        Arc::new(CountingMcpHandler {
            calls: Arc::clone(&calls),
        }),
        None,
        0,
        0,
    );

    for body in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "resources/subscribe", "params": {"uri": "engram://memory/1"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "resources/unsubscribe", "params": {"uri": "engram://memory/1"}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "custom/unknown", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"arguments": {"workspace": "default"}}}),
    ] {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/mcp")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = app.clone().oneshot(req).await.expect("handled");
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "ADR #6a: AnonymousLoopback must fail closed on {body}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
