//! Document ingestion handler.

use serde_json::{json, Value};

use super::HandlerContext;

pub fn ingest_document(ctx: &HandlerContext, params: Value) -> Value {
    use crate::intelligence::{DocumentFormat, DocumentIngestor, IngestConfig};
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct IngestParams {
        path: String,
        format: Option<String>,
        chunk_size: Option<usize>,
        overlap: Option<usize>,
        max_file_size: Option<u64>,
        tags: Option<Vec<String>>,
    }

    let input: IngestParams = match serde_json::from_value(params) {
        Ok(i) => i,
        Err(e) => return json!({"error": e.to_string()}),
    };

    let format = match input.format.as_deref() {
        None | Some("auto") => None,
        Some("md") | Some("markdown") => Some(DocumentFormat::Markdown),
        Some("pdf") => Some(DocumentFormat::Pdf),
        Some(other) => {
            return json!({"error": format!("Invalid format: {}", other)});
        }
    };

    let default_config = IngestConfig::default();
    let config = IngestConfig {
        format,
        chunk_size: input.chunk_size.unwrap_or(default_config.chunk_size),
        overlap: input.overlap.unwrap_or(default_config.overlap),
        max_file_size: input.max_file_size.unwrap_or(default_config.max_file_size),
        extra_tags: input.tags.unwrap_or_default(),
    };

    if let Err(e) = ctx.storage.refuse_active_sqlite_artifact(&input.path) {
        return json!({"error": e.to_string()});
    }

    let ingestor = DocumentIngestor::new(&ctx.storage);
    match ingestor.ingest_file_with_bytes(&input.path, config) {
        Ok((result, consumed_bytes)) => {
            // Phase L: best-effort attestation bound directly to the exact bytes
            // consumed during ingestion (never reopens the pathname).
            #[cfg(feature = "attestation")]
            {
                use crate::attestation::chain::MAX_DOCUMENT_BYTES;
                use crate::attestation::AttestationChain;
                let chain = AttestationChain::new(ctx.storage.clone());
                let doc_name = std::path::Path::new(&input.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| input.path.clone());
                if consumed_bytes.len() <= MAX_DOCUMENT_BYTES {
                    if let Err(e) = chain.log_document(&consumed_bytes, &doc_name, None, &[], None)
                    {
                        tracing::warn!(
                            document = %crate::observability::redact::opaque(&doc_name),
                            error = %crate::observability::redact::redacted(&e),
                            "Attestation hook (ingest_document): failed to log document"
                        );
                    }
                } else {
                    tracing::warn!(
                        document = %crate::observability::redact::opaque(&doc_name),
                        bytes = consumed_bytes.len(),
                        max_bytes = MAX_DOCUMENT_BYTES,
                        "Attestation hook (ingest_document): skipped oversized document"
                    );
                }
            }
            #[cfg(not(feature = "attestation"))]
            let _ = consumed_bytes;
            json!(result)
        }
        Err(e) => json!({"error": e.to_string()}),
    }
}
