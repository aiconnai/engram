use crate::error::EngramError;
use std::collections::HashMap;

use crate::storage::backend::{DerivedIndexHealth, DerivedIndexStatus, HealthStatus};

use super::{MeilisearchBackend, MEMORIES_INDEX};

pub(super) fn health_check(backend: &MeilisearchBackend) -> Result<HealthStatus, EngramError> {
    health_check_with_source(backend, None)
}

pub(super) fn health_check_with_source(
    backend: &MeilisearchBackend,
    expected_source_count: Option<i64>,
) -> Result<HealthStatus, EngramError> {
    backend.rt.block_on(async {
        match backend.client.health().await {
            Ok(_) => {
                let index_health = backend.client.index(MEMORIES_INDEX).get_stats().await;
                let derived_indexes = match index_health {
                    Ok(index_stats) => {
                        let num_docs = index_stats.number_of_documents as i64;
                        let is_indexing_str = index_stats.is_indexing.to_string();
                        let mut meta = HashMap::new();
                        meta.insert("index_name".to_string(), MEMORIES_INDEX.to_string());
                        meta.insert("indexed_count".to_string(), num_docs.to_string());
                        meta.insert("is_indexing".to_string(), is_indexing_str);

                        match expected_source_count {
                            Some(raw_source) => {
                                let source_count = raw_source.max(0);
                                let pending_count = (source_count - num_docs).max(0);
                                let orphaned_count = (num_docs - source_count).max(0);
                                let status = if orphaned_count > 0 {
                                    DerivedIndexStatus::Degraded
                                } else if pending_count > 0 {
                                    DerivedIndexStatus::Backlogged
                                } else {
                                    DerivedIndexStatus::Healthy
                                };
                                meta.insert("source_count".to_string(), source_count.to_string());
                                meta.insert("source_verified".to_string(), "true".to_string());
                                meta.insert(
                                    "verification_mode".to_string(),
                                    "count_parity".to_string(),
                                );
                                vec![DerivedIndexHealth {
                                    pending_count,
                                    orphaned_count,
                                    ..DerivedIndexHealth::external(
                                        MEMORIES_INDEX,
                                        status,
                                        source_count,
                                        num_docs,
                                        meta,
                                    )
                                }]
                            }
                            None => {
                                // Without a SQLite source count, never fabricate source_count == num_docs.
                                meta.insert("source_verified".to_string(), "false".to_string());
                                meta.insert("drift_unknown".to_string(), "true".to_string());
                                vec![DerivedIndexHealth::external(
                                    MEMORIES_INDEX,
                                    DerivedIndexStatus::Healthy,
                                    0,
                                    num_docs,
                                    meta,
                                )]
                            }
                        }
                    }
                    Err(e) => {
                        let err_msg = e.to_string();
                        let mut meta = HashMap::new();
                        meta.insert("index_name".to_string(), MEMORIES_INDEX.to_string());
                        meta.insert("error".to_string(), err_msg);
                        vec![DerivedIndexHealth::external(
                            MEMORIES_INDEX,
                            DerivedIndexStatus::Unavailable,
                            expected_source_count.map(|v| v.max(0)).unwrap_or(0),
                            0,
                            meta,
                        )]
                    }
                };

                let healthy = derived_indexes
                    .iter()
                    .all(|idx| idx.status == DerivedIndexStatus::Healthy);
                let error = if healthy {
                    None
                } else {
                    derived_indexes.iter().find_map(|idx| match idx.status {
                        DerivedIndexStatus::Healthy => None,
                        DerivedIndexStatus::Unavailable => idx.details.get("error").cloned().or_else(|| {
                            Some(format!("Meilisearch index '{}' is unavailable", idx.name))
                        }),
                        DerivedIndexStatus::Degraded | DerivedIndexStatus::Backlogged => Some(format!(
                            "Meilisearch index '{}' is {:?} (source_count={}, indexed_count={}, pending={}, orphaned={})",
                            idx.name, idx.status, idx.source_count, idx.indexed_count, idx.pending_count, idx.orphaned_count
                        )),
                    })
                };

                Ok(HealthStatus {
                    healthy,
                    latency_ms: 0.0,
                    error,
                    details: HashMap::from([("backend".to_string(), "meilisearch".to_string())]),
                    derived_indexes,
                })
            }
            Err(e) => Ok(HealthStatus {
                healthy: false,
                latency_ms: 0.0,
                error: Some(e.to_string()),
                details: HashMap::from([("backend".to_string(), "meilisearch".to_string())]),
                derived_indexes: vec![DerivedIndexHealth::external(
                    MEMORIES_INDEX,
                    DerivedIndexStatus::Unavailable,
                    0,
                    0,
                    HashMap::from([
                        ("index_name".to_string(), MEMORIES_INDEX.to_string()),
                        ("error".to_string(), e.to_string()),
                    ]),
                )],
            }),
        }
    })
}
