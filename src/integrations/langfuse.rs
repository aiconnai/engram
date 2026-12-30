//! Langfuse integration for observability-to-memory pipeline (Phase 3 - ENG-35)
//!
//! This module provides integration with Langfuse for:
//! - Fetching traces and generations
//! - Extracting patterns from successful/failed prompts
//! - Converting traces to memories automatically
//!
//! All code is feature-gated behind `#[cfg(feature = "langfuse")]`

use crate::error::{EngramError, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Langfuse API error
#[derive(Debug, thiserror::Error)]
pub enum LangfuseError {
    #[error("Langfuse API error: {0}")]
    ApiError(String),
    #[error("Langfuse connection error: {0}")]
    ConnectionError(String),
    #[error("Langfuse authentication failed")]
    AuthenticationFailed,
    #[error("Rate limited by Langfuse API")]
    RateLimited,
}

impl From<LangfuseError> for EngramError {
    fn from(e: LangfuseError) -> Self {
        EngramError::Internal(e.to_string())
    }
}

/// Validate a Langfuse base URL to prevent SSRF attacks.
///
/// Rules:
/// - Must parse as a valid URL with `https://` (or `http://` only when `ENGRAM_ALLOW_HTTP_INTEGRATIONS=1`)
/// - Must not embed userinfo (`user:pass@`), query string, or fragment
/// - Must not target loopback (`127.0.0.0/8`, `::1`, `localhost`, `*.localhost`),
///   private/internal RFC1918/ULA/CGNAT ranges, link-local/cloud metadata
///   (`169.254.0.0/16`, `fe80::/10`, `fd00:ec2::254`, `metadata.google.internal`),
///   IPv4-mapped/IPv4-compatible/NAT64 IPv6 equivalents, or unspecified/multicast/broadcast addresses.
pub fn validate_base_url(url: &str) -> Result<()> {
    let allow_http = std::env::var("ENGRAM_ALLOW_HTTP_INTEGRATIONS")
        .map(|v| v == "1")
        .unwrap_or(false);

    validate_base_url_with_policy(url, allow_http)
}

fn validate_base_url_with_policy(url: &str, allow_http: bool) -> Result<()> {
    crate::http_client::validate_outbound_url(
        url,
        crate::http_client::DestinationPolicy::PublicOnly,
        allow_http,
        "LANGFUSE_BASE_URL",
    )
    .map(|_| ())
}

pub(crate) fn validate_trace_id(raw: &str) -> Result<&str> {
    let id = raw.trim();
    if id.is_empty() || id.len() > 128 {
        return Err(EngramError::InvalidInput(
            "trace_id must be a non-empty identifier up to 128 characters".to_string(),
        ));
    }
    if id == "."
        || id == ".."
        || id.contains("..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(EngramError::InvalidInput(
            "trace_id may contain only ASCII letters, digits, '.', '-', and '_' without '.' or '..' segments"
                .to_string(),
        ));
    }
    Ok(id)
}

/// Langfuse configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LangfuseConfig {
    pub public_key: String,
    pub secret_key: String,
    pub base_url: String,
}

impl LangfuseConfig {
    /// Fallible configuration loader from environment variables.
    ///
    /// Returns `Ok(None)` when required credentials are unset, or `Err` when
    /// `LANGFUSE_BASE_URL` fails SSRF validation. Never panics.
    pub(crate) fn try_from_env() -> Result<Option<Self>> {
        let Some(public_key) = std::env::var("LANGFUSE_PUBLIC_KEY").ok() else {
            return Ok(None);
        };
        let Some(secret_key) = std::env::var("LANGFUSE_SECRET_KEY").ok() else {
            return Ok(None);
        };
        let base_url = std::env::var("LANGFUSE_BASE_URL")
            .unwrap_or_else(|_| "https://cloud.langfuse.com".to_string());

        Self::try_from_parts(public_key, secret_key, base_url).map(Some)
    }

    pub(crate) fn try_from_parts(
        public_key: String,
        secret_key: String,
        base_url: String,
    ) -> Result<Self> {
        validate_base_url(&base_url)?;
        Ok(Self {
            public_key,
            secret_key,
            base_url,
        })
    }

    /// Create config from environment variables.
    ///
    /// Returns `None` if required keys are missing or `LANGFUSE_BASE_URL`
    /// fails security validation (logging a warning rather than panicking).
    /// Use `ENGRAM_ALLOW_HTTP_INTEGRATIONS=1` to permit `http://` in development only.
    pub fn from_env() -> Option<Self> {
        match Self::try_from_env() {
            Ok(config) => config,
            Err(e) => {
                tracing::warn!(
                    target = "engram::integrations::langfuse",
                    error = %crate::observability::redact::redacted(&e),
                    "Ignoring invalid LANGFUSE_BASE_URL configuration"
                );
                None
            }
        }
    }
}

/// A trace from Langfuse
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trace {
    pub id: String,
    pub name: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub input: Option<serde_json::Value>,
    pub output: Option<serde_json::Value>,
    pub metadata: Option<HashMap<String, serde_json::Value>>,
    pub tags: Vec<String>,
    pub timestamp: DateTime<Utc>,
    pub level: Option<String>,
    pub status_message: Option<String>,
    pub scores: Vec<TraceScore>,
}

/// A score attached to a trace
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceScore {
    pub name: String,
    pub value: f64,
    pub comment: Option<String>,
}

/// A generation (LLM call) within a trace
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceGeneration {
    pub id: String,
    pub trace_id: String,
    pub name: Option<String>,
    pub model: Option<String>,
    pub input: Option<serde_json::Value>,
    pub output: Option<serde_json::Value>,
    pub usage: Option<GenerationUsage>,
    pub metadata: Option<HashMap<String, serde_json::Value>>,
    pub status_message: Option<String>,
    pub level: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub completion_start_time: Option<DateTime<Utc>>,
    pub end_time: Option<DateTime<Utc>>,
}

/// Token usage for a generation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationUsage {
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
}

/// Sync task status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTask {
    pub task_id: String,
    pub task_type: String,
    pub status: SyncStatus,
    pub progress_percent: i32,
    pub traces_processed: i64,
    pub memories_created: i64,
    pub error_message: Option<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Sync status enum
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncStatus {
    Running,
    Completed,
    Failed,
}

/// Progress update for sync operations
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncProgress {
    pub traces_processed: i64,
    pub memories_created: i64,
    pub errors: Vec<String>,
    pub last_trace_id: Option<String>,
}

/// Pattern extraction result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternExtraction {
    pub pattern_type: PatternType,
    pub description: String,
    pub confidence: f64,
    pub source_trace_ids: Vec<String>,
    pub suggested_memory_type: String,
    pub suggested_content: String,
    pub suggested_tags: Vec<String>,
}

/// Types of patterns that can be extracted
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternType {
    SuccessfulPrompt,
    ErrorPattern,
    UserPreference,
    ToolUsage,
    WorkflowPattern,
}

const MAX_LANGFUSE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LANGFUSE_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Langfuse API client
pub struct LangfuseClient {
    /// Fallible validated client (`Ok` only when `config.base_url` passed SSRF checks and
    /// `try_validated_client` succeeded with `Policy::none()`, DNS resolver, and timeouts).
    client: std::result::Result<reqwest::Client, String>,
    config: LangfuseConfig,
}

impl LangfuseClient {
    /// Fallible constructor enforcing SSRF validation, connection-time DNS checking,
    /// `redirect::Policy::none()`, and bounded timeouts with zero insecure fallback.
    pub(crate) fn try_new(config: LangfuseConfig) -> Result<Self> {
        validate_base_url(&config.base_url)?;
        let client = crate::http_client::try_validated_client(
            crate::http_client::DestinationPolicy::PublicOnly,
            None,
        )?;
        Ok(Self {
            client: Ok(client),
            config,
        })
    }

    /// Create a new Langfuse client.
    ///
    /// Enforces `validate_base_url` and fail-closed client construction (redirects disabled,
    /// DNS-validated, bounded timeouts). If validation or client construction fails, all
    /// requests fail closed with `LangfuseError::ConnectionError` without opening a socket.
    pub fn new(config: LangfuseConfig) -> Self {
        let client = match validate_base_url(&config.base_url) {
            Ok(()) => crate::http_client::try_validated_client(
                crate::http_client::DestinationPolicy::PublicOnly,
                None,
            )
            .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        Self { client, config }
    }

    /// Create client from environment variables
    pub fn from_env() -> Option<Self> {
        LangfuseConfig::from_env().and_then(|cfg| Self::try_new(cfg).ok())
    }

    fn validated_client(&self) -> Result<&reqwest::Client> {
        self.client
            .as_ref()
            .map_err(|e| LangfuseError::ConnectionError(e.clone()).into())
    }

    fn build_endpoint_url(&self, segments: &[&str]) -> Result<reqwest::Url> {
        let mut url = reqwest::Url::parse(self.config.base_url.trim_end_matches('/'))
            .map_err(|e| EngramError::InvalidInput(format!("Invalid LANGFUSE_BASE_URL: {e}")))?;
        {
            let mut path = url.path_segments_mut().map_err(|_| {
                EngramError::InvalidInput("LANGFUSE_BASE_URL cannot be a base URL".to_string())
            })?;
            path.pop_if_empty();
            for seg in segments {
                path.push(seg);
            }
        }
        Ok(url)
    }

    /// Test connection to Langfuse
    pub async fn test_connection(&self) -> Result<bool> {
        let client = self.validated_client()?;
        let url = self.build_endpoint_url(&["api", "public", "health"])?;

        let response = client
            .get(url)
            .send()
            .await
            .map_err(|e| LangfuseError::ConnectionError(e.to_string()))?;

        Ok(response.status().is_success())
    }

    /// Fetch traces since a given timestamp
    pub async fn fetch_traces(&self, since: DateTime<Utc>, limit: usize) -> Result<Vec<Trace>> {
        let client = self.validated_client()?;
        let url = self.build_endpoint_url(&["api", "public", "traces"])?;
        let bounded_limit = limit.clamp(1, 1000);

        let response = client
            .get(url)
            .basic_auth(&self.config.public_key, Some(&self.config.secret_key))
            .query(&[
                ("fromTimestamp", since.to_rfc3339()),
                ("limit", bounded_limit.to_string()),
            ])
            .send()
            .await
            .map_err(|e| LangfuseError::ConnectionError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(LangfuseError::AuthenticationFailed.into());
        }

        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(LangfuseError::RateLimited.into());
        }

        if !response.status().is_success() {
            let status = response.status();
            let body = read_error_body(response).await;
            return Err(LangfuseError::ApiError(format!("Status {}: {}", status, body)).into());
        }

        #[derive(Deserialize)]
        struct TraceResponse {
            data: Vec<Trace>,
        }

        let raw =
            crate::http_client::read_response_body_bounded(response, MAX_LANGFUSE_RESPONSE_BYTES)
                .await
                .map_err(|e| LangfuseError::ApiError(e.to_string()))?;
        let trace_response: TraceResponse = serde_json::from_slice(&raw)
            .map_err(|e| LangfuseError::ApiError(format!("Failed to parse response: {}", e)))?;

        Ok(trace_response.data)
    }

    /// Fetch generations for a specific trace
    pub async fn fetch_generations(&self, trace_id: &str) -> Result<Vec<TraceGeneration>> {
        let client = self.validated_client()?;
        let trace_id = validate_trace_id(trace_id)?;
        let url = self.build_endpoint_url(&["api", "public", "observations"])?;

        let response = client
            .get(url)
            .basic_auth(&self.config.public_key, Some(&self.config.secret_key))
            .query(&[("traceId", trace_id), ("type", "GENERATION")])
            .send()
            .await
            .map_err(|e| LangfuseError::ConnectionError(e.to_string()))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = read_error_body(response).await;
            return Err(LangfuseError::ApiError(format!("Status {}: {}", status, body)).into());
        }

        #[derive(Deserialize)]
        struct GenerationResponse {
            data: Vec<TraceGeneration>,
        }

        let raw =
            crate::http_client::read_response_body_bounded(response, MAX_LANGFUSE_RESPONSE_BYTES)
                .await
                .map_err(|e| LangfuseError::ApiError(e.to_string()))?;
        let gen_response: GenerationResponse = serde_json::from_slice(&raw)
            .map_err(|e| LangfuseError::ApiError(format!("Failed to parse response: {}", e)))?;

        Ok(gen_response.data)
    }

    /// Fetch a single trace by ID
    pub async fn fetch_trace(&self, trace_id: &str) -> Result<Option<Trace>> {
        let client = self.validated_client()?;
        let trace_id = validate_trace_id(trace_id)?;
        let url = self.build_endpoint_url(&["api", "public", "traces", trace_id])?;

        let response = client
            .get(url)
            .basic_auth(&self.config.public_key, Some(&self.config.secret_key))
            .send()
            .await
            .map_err(|e| LangfuseError::ConnectionError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !response.status().is_success() {
            let status = response.status();
            let body = read_error_body(response).await;
            return Err(LangfuseError::ApiError(format!("Status {}: {}", status, body)).into());
        }

        let raw =
            crate::http_client::read_response_body_bounded(response, MAX_LANGFUSE_RESPONSE_BYTES)
                .await
                .map_err(|e| LangfuseError::ApiError(e.to_string()))?;
        let trace: Trace = serde_json::from_slice(&raw)
            .map_err(|e| LangfuseError::ApiError(format!("Failed to parse response: {}", e)))?;

        Ok(Some(trace))
    }
}

async fn read_error_body(response: reqwest::Response) -> String {
    match crate::http_client::read_response_body_bounded(response, MAX_LANGFUSE_ERROR_BODY_BYTES)
        .await
    {
        Ok(bytes) => String::from_utf8_lossy(&bytes).chars().take(1000).collect(),
        Err(e) => format!("<error body unavailable: {e}>"),
    }
}

/// Extract patterns from traces
pub fn extract_patterns(traces: &[Trace]) -> Vec<PatternExtraction> {
    let mut patterns = Vec::new();

    // Group traces by success/failure
    let successful: Vec<_> = traces
        .iter()
        .filter(|t| {
            t.scores
                .iter()
                .any(|s| s.name.to_lowercase().contains("success") && s.value > 0.7)
        })
        .collect();

    let failed: Vec<_> = traces
        .iter()
        .filter(|t| t.level.as_deref() == Some("ERROR") || t.status_message.is_some())
        .collect();

    // Extract successful prompt patterns
    if successful.len() >= 3 {
        patterns.push(PatternExtraction {
            pattern_type: PatternType::SuccessfulPrompt,
            description: format!(
                "Found {} successful traces with high scores",
                successful.len()
            ),
            confidence: 0.8,
            source_trace_ids: successful.iter().take(5).map(|t| t.id.clone()).collect(),
            suggested_memory_type: "procedural".to_string(),
            suggested_content: format!("Successful pattern from {} traces", successful.len()),
            suggested_tags: vec![
                "langfuse".to_string(),
                "pattern".to_string(),
                "success".to_string(),
            ],
        });
    }

    // Extract error patterns
    if failed.len() >= 3 {
        let error_messages: Vec<_> = failed
            .iter()
            .filter_map(|t| t.status_message.as_ref())
            .collect();

        patterns.push(PatternExtraction {
            pattern_type: PatternType::ErrorPattern,
            description: format!("Found {} traces with errors", failed.len()),
            confidence: 0.7,
            source_trace_ids: failed.iter().take(5).map(|t| t.id.clone()).collect(),
            suggested_memory_type: "issue".to_string(),
            suggested_content: format!(
                "Error pattern: {} occurrences. Sample errors: {:?}",
                failed.len(),
                error_messages.into_iter().take(3).collect::<Vec<_>>()
            ),
            suggested_tags: vec![
                "langfuse".to_string(),
                "pattern".to_string(),
                "error".to_string(),
            ],
        });
    }

    // Extract user preference patterns (repeated choices)
    let mut user_actions: HashMap<String, i32> = HashMap::new();
    for trace in traces {
        if let Some(user_id) = &trace.user_id {
            if let Some(name) = &trace.name {
                let key = format!("{}:{}", user_id, name);
                *user_actions.entry(key).or_insert(0) += 1;
            }
        }
    }

    for (key, count) in user_actions {
        if count >= 5 {
            patterns.push(PatternExtraction {
                pattern_type: PatternType::UserPreference,
                description: format!("User preference: {} (seen {} times)", key, count),
                confidence: (count as f64 / 10.0).min(0.95),
                source_trace_ids: vec![],
                suggested_memory_type: "preference".to_string(),
                suggested_content: format!("User frequently uses: {}", key),
                suggested_tags: vec!["langfuse".to_string(), "preference".to_string()],
            });
        }
    }

    patterns
}

/// Convert a trace to memory content
pub fn trace_to_memory_content(trace: &Trace, generations: &[TraceGeneration]) -> String {
    let mut content = String::new();

    // Add trace info
    if let Some(name) = &trace.name {
        content.push_str(&format!("# {}\n\n", name));
    }

    content.push_str(&format!("**Trace ID:** {}\n", trace.id));
    content.push_str(&format!("**Timestamp:** {}\n", trace.timestamp));

    if let Some(user_id) = &trace.user_id {
        content.push_str(&format!("**User:** {}\n", user_id));
    }

    if let Some(session_id) = &trace.session_id {
        content.push_str(&format!("**Session:** {}\n", session_id));
    }

    // Add input/output
    if let Some(input) = &trace.input {
        content.push_str(&format!(
            "\n## Input\n```json\n{}\n```\n",
            serde_json::to_string_pretty(input).unwrap_or_default()
        ));
    }

    if let Some(output) = &trace.output {
        content.push_str(&format!(
            "\n## Output\n```json\n{}\n```\n",
            serde_json::to_string_pretty(output).unwrap_or_default()
        ));
    }

    // Add scores
    if !trace.scores.is_empty() {
        content.push_str("\n## Scores\n");
        for score in &trace.scores {
            content.push_str(&format!("- **{}:** {:.2}", score.name, score.value));
            if let Some(comment) = &score.comment {
                content.push_str(&format!(" ({})", comment));
            }
            content.push('\n');
        }
    }

    // Add generations
    if !generations.is_empty() {
        content.push_str("\n## Generations\n");
        for gen in generations {
            if let Some(model) = &gen.model {
                content.push_str(&format!("\n### {} ({})\n", gen.id, model));
            } else {
                content.push_str(&format!("\n### {}\n", gen.id));
            }

            if let Some(usage) = &gen.usage {
                if let Some(total) = usage.total_tokens {
                    content.push_str(&format!("Tokens: {}\n", total));
                }
            }
        }
    }

    content
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── validate_base_url tests ───────────────────────────────────────────────

    #[test]
    fn test_validate_base_url_rejects_http() {
        let result = validate_base_url("http://cloud.langfuse.com");
        assert!(result.is_err(), "http:// must be rejected");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("https"),
            "error should mention https requirement, got: {msg}"
        );
    }

    #[test]
    fn test_validate_base_url_rejects_link_local() {
        let result = validate_base_url("https://169.254.169.254/latest/meta-data");
        assert!(result.is_err(), "link-local address must be rejected");
    }

    #[test]
    fn test_validate_base_url_rejects_loopback_localhost() {
        let result = validate_base_url("https://localhost/api");
        assert!(result.is_err(), "localhost must be rejected");
    }

    #[test]
    fn test_validate_base_url_rejects_loopback_ipv4() {
        let result = validate_base_url("https://127.0.0.1/api");
        assert!(result.is_err(), "127.0.0.1 must be rejected");
    }

    #[test]
    fn test_validate_base_url_rejects_loopback_ipv6() {
        let result = validate_base_url("https://[::1]/api");
        assert!(result.is_err(), "::1 must be rejected");
    }

    #[test]
    fn test_validate_base_url_accepts_https_public() {
        let result = validate_base_url("https://cloud.langfuse.com");
        assert!(
            result.is_ok(),
            "public https URL must be accepted, got: {result:?}"
        );
    }

    #[test]
    fn test_validate_base_url_accepts_custom_https() {
        let result = validate_base_url("https://api.langfuse.com");
        assert!(result.is_ok(), "custom https URL must be accepted");
    }

    #[test]
    fn test_validate_base_url_blocks_ssrf_bypass_variants() {
        let blocked = [
            "https://127.0.0.2/api",
            "https://127.255.255.254/api",
            "https://[::ffff:127.0.0.1]/api",
            "https://[::ffff:169.254.169.254]/latest/meta-data",
            "https://[fe80::1]/api",
            "https://[fd00:ec2::254]/latest/meta-data",
            "https://10.0.0.1/api",
            "https://172.16.0.1/api",
            "https://192.168.1.1/api",
            "https://100.64.0.1/api",
            "https://0.0.0.0/api",
            "https://2130706433/api",
            "https://sub.localhost/api",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://user:pass@cloud.langfuse.com",
            "https://cloud.langfuse.com?redirect=http://127.0.0.1",
            "file:///etc/passwd",
        ];
        for url in blocked {
            assert!(
                validate_base_url(url).is_err(),
                "expected SSRF URL to be rejected: {url}"
            );
        }
        // Even with allow_http = true, non-http(s) schemes and private/metadata hosts remain blocked.
        assert!(validate_base_url_with_policy("file:///etc/passwd", true).is_err());
        assert!(validate_base_url_with_policy("http://127.0.0.2", true).is_err());
        assert!(validate_base_url_with_policy("http://cloud.langfuse.com", true).is_ok());
    }

    #[test]
    fn test_try_from_parts_returns_err_without_panicking() {
        let err = LangfuseConfig::try_from_parts(
            "pk-test".to_string(),
            "sk-test".to_string(),
            "https://127.0.0.2".to_string(),
        )
        .expect_err("unsafe base_url must return Err rather than panicking");
        assert!(matches!(err, EngramError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn test_langfuse_client_new_fails_closed_on_invalid_config() {
        let client = LangfuseClient::new(LangfuseConfig {
            public_key: "pk".to_string(),
            secret_key: "sk".to_string(),
            base_url: "https://127.0.0.1".to_string(),
        });
        assert!(client.test_connection().await.is_err());
        assert!(client.fetch_trace("trace-1").await.is_err());
    }

    #[test]
    fn test_validate_trace_id_rejects_path_traversal_and_dots() {
        assert_eq!(
            validate_trace_id("trace_123-abc.1").unwrap(),
            "trace_123-abc.1"
        );
        for bad in ["", ".", "..", "../admin", "a/b", "id?x=1", "id#frag"] {
            assert!(
                validate_trace_id(bad).is_err(),
                "expected invalid trace_id to be rejected: {bad:?}"
            );
        }
    }

    // ── existing tests ────────────────────────────────────────────────────────

    #[test]
    fn test_config_from_env() {
        // This test just verifies the function doesn't panic
        // Actual env vars won't be set in tests
        let _ = LangfuseConfig::from_env();
    }

    #[test]
    fn test_extract_patterns_empty() {
        let patterns = extract_patterns(&[]);
        assert!(patterns.is_empty());
    }

    #[test]
    fn test_trace_to_memory_content() {
        let trace = Trace {
            id: "test-123".to_string(),
            name: Some("Test Trace".to_string()),
            user_id: Some("user-1".to_string()),
            session_id: None,
            input: Some(serde_json::json!({"query": "hello"})),
            output: Some(serde_json::json!({"response": "world"})),
            metadata: None,
            tags: vec!["test".to_string()],
            timestamp: Utc::now(),
            level: None,
            status_message: None,
            scores: vec![TraceScore {
                name: "quality".to_string(),
                value: 0.9,
                comment: None,
            }],
        };

        let content = trace_to_memory_content(&trace, &[]);
        assert!(content.contains("Test Trace"));
        assert!(content.contains("test-123"));
        assert!(content.contains("quality"));
    }
}
