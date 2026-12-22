use duckdb::Connection as DuckdbConnection;

use crate::error::Result;
use tracing::{debug, warn};

use super::types::{validate_sqlite_path, TemporalGraph};

impl TemporalGraph {
    /// Open an in-memory DuckDB session attached to `sqlite_path`.
    ///
    /// Steps performed:
    /// - Validate `sqlite_path` (no single quotes, no null bytes, no `..` components).
    /// - Install + load the bundled `sqlite` scanner extension.
    /// - Attach the SQLite database as the catalog `engram` (read-only).
    /// - Attempt to install + load `duckpgq`; failures are non-fatal.
    /// - If PGQ loaded, register a property graph over `graph_entities` /
    ///   `temporal_edges`.
    ///
    /// G1 (INVARIANTS #27): DuckDB's `sqlite` scanner uses its own SQLite
    /// library copy, whose lock bookkeeping is separate from rusqlite's. When
    /// it closes its descriptor on a database that this process also has
    /// open through `Storage`, the process's POSIX locks on that file are
    /// dropped (sqlite.org "How To Corrupt", multiple copies of SQLite).
    /// Never pass the active database: attach `Storage::snapshot_copy()`, as
    /// the MCP handlers do.
    pub fn new(sqlite_path: &str) -> Result<Self> {
        validate_sqlite_path(sqlite_path)?;

        let conn = DuckdbConnection::open_in_memory()?;

        // DuckDB 1.5.6 can fail when common_subplan rewrites recursive
        // self-joins over an attached SQLite table. Scope the workaround to
        // this private graph connection and leave the other optimizers on.
        conn.execute_batch("SET disabled_optimizers = 'common_subplan'")?;

        // --- SQLite scanner extension -----------------------------------------
        // The bundled DuckDB already ships the sqlite extension; INSTALL is
        // effectively a no-op when it is already present.
        conn.execute_batch("INSTALL sqlite; LOAD sqlite;")?;

        // --- Attach the SQLite file read-only --------------------------------
        // Defense-in-depth: escape single quotes even though validate_sqlite_path
        // already rejects them.
        let safe_path = sqlite_path.replace('\'', "''");
        conn.execute_batch(&format!(
            "ATTACH '{path}' AS engram (TYPE SQLITE, READ_ONLY);",
            path = safe_path
        ))?;

        // --- Optional: duckpgq extension -------------------------------------
        let has_pgq = Self::try_load_pgq(&conn);

        Ok(Self {
            conn,
            has_pgq,
            sqlite_path: sqlite_path.to_string(),
        })
    }

    /// Attempt to install and load `duckpgq`, then register the property graph.
    ///
    /// Returns `true` on full success, `false` on any error (with a warning
    /// logged so the caller gets visibility without a hard failure).
    fn try_load_pgq(conn: &DuckdbConnection) -> bool {
        // Install extension — may fail if the registry is unavailable.
        if let Err(e) = conn.execute_batch("INSTALL duckpgq FROM community;") {
            warn!(
                "duckpgq install failed (graph pattern matching unavailable): {}",
                e
            );
            return false;
        }

        if let Err(e) = conn.execute_batch("LOAD duckpgq;") {
            warn!(
                "duckpgq load failed (graph pattern matching unavailable): {}",
                e
            );
            return false;
        }

        // Register the property graph over the attached SQLite tables.
        let pgq_ddl = r#"
            CREATE OR REPLACE PROPERTY GRAPH knowledge_graph
            VERTEX TABLES (engram.graph_entities)
            EDGE TABLES (
                engram.temporal_edges
                SOURCE KEY (from_id) REFERENCES graph_entities(id)
                DESTINATION KEY (to_id) REFERENCES graph_entities(id)
                LABEL relation
            );
        "#;

        if let Err(e) = conn.execute_batch(pgq_ddl) {
            warn!("duckpgq property graph creation failed: {}", e);
            return false;
        }

        debug!("duckpgq property graph 'knowledge_graph' created successfully");
        true
    }

    /// Whether the `duckpgq` extension loaded and the property graph is active.
    ///
    /// When `false`, graph pattern (`MATCH`) queries are unavailable; use
    /// standard SQL over `engram.temporal_edges` / `engram.graph_entities`.
    pub fn has_pgq(&self) -> bool {
        self.has_pgq
    }

    /// Re-attach the SQLite file to reflect writes committed since the last
    /// attach.
    ///
    /// DuckDB caches the SQLite file at attach time; this detach + re-attach
    /// cycle is the canonical way to pick up new data without restarting the
    /// DuckDB session.
    pub fn refresh(&self) -> Result<()> {
        // Detach the existing catalog.
        self.conn.execute_batch("DETACH engram;")?;

        // Re-attach read-only.  Path was validated in new(); escape as
        // defense-in-depth.
        let safe_path = self.sqlite_path.replace('\'', "''");
        self.conn.execute_batch(&format!(
            "ATTACH '{path}' AS engram (TYPE SQLITE, READ_ONLY);",
            path = safe_path
        ))?;

        debug!(
            "TemporalGraph: re-attached SQLite at '{}'",
            self.sqlite_path
        );
        Ok(())
    }
}
