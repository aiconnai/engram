//! BM25 full-text search implementation (RML-876)
//!
//! Uses SQLite FTS5 with BM25 ranking for high-quality keyword search.

use super::hydration::load_memories_with_tags;
use super::with_read_snapshot;
use chrono::Utc;
use rusqlite::Connection;

use crate::error::{EngramError, Result};
use crate::storage::filter::{parse_filter, SqlBuilder};
use crate::text_util::{ceil_char_boundary, floor_char_boundary};
use crate::types::{MatchInfo, Memory, MemoryId, MemoryScope, SearchStrategy};

/// BM25 search result with score
#[derive(Debug)]
pub struct Bm25Result {
    pub memory: Memory,
    pub score: f32,
    pub matched_terms: Vec<String>,
    pub highlights: Vec<String>,
}

/// Perform BM25 search using FTS5
pub fn bm25_search(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
) -> Result<Vec<Bm25Result>> {
    bm25_search_with_options(conn, query, limit, explain, None)
}

/// Perform BM25 search with optional scope filtering
pub fn bm25_search_with_options(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
) -> Result<Vec<Bm25Result>> {
    bm25_search_with_filter(conn, query, limit, explain, scope, None)
}

/// Perform BM25 search with optional scope and advanced filter
pub fn bm25_search_with_filter(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
    filter: Option<&serde_json::Value>,
) -> Result<Vec<Bm25Result>> {
    bm25_search_full(conn, query, limit, explain, scope, filter, false)
}

/// Perform BM25 search with all options including transcript exclusion
pub fn bm25_search_full(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
    filter: Option<&serde_json::Value>,
    include_transcripts: bool,
) -> Result<Vec<Bm25Result>> {
    bm25_search_complete(
        conn,
        query,
        limit,
        explain,
        scope,
        filter,
        include_transcripts,
        false, // include_archived defaults to false
        None,
        None,
        None,
    )
}

/// Perform BM25 search with all options including workspace and tier filters
pub fn bm25_search_complete(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
    filter: Option<&serde_json::Value>,
    include_transcripts: bool,
    include_archived: bool,
    workspace: Option<&str>,
    workspaces: Option<&[String]>,
    tier: Option<&crate::types::MemoryTier>,
) -> Result<Vec<Bm25Result>> {
    bm25_search_complete_with_scope_path(
        conn,
        query,
        limit,
        explain,
        scope,
        filter,
        include_transcripts,
        include_archived,
        workspace,
        workspaces,
        tier,
        None,
    )
}

/// Perform BM25 search with all options including workspace, tier, and scope_path prefix filter.
///
/// `scope_path` enables hierarchical filtering: passing `"global/org:acme"` will match memories
/// at `"global/org:acme"` **and** any descendant scope like `"global/org:acme/user:alice"`.
#[allow(clippy::too_many_arguments)]
pub fn bm25_search_complete_with_scope_path(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
    filter: Option<&serde_json::Value>,
    include_transcripts: bool,
    include_archived: bool,
    workspace: Option<&str>,
    workspaces: Option<&[String]>,
    tier: Option<&crate::types::MemoryTier>,
    scope_path: Option<&str>,
) -> Result<Vec<Bm25Result>> {
    bm25_search_complete_with_options(
        conn,
        query,
        limit,
        explain,
        scope,
        filter,
        include_transcripts,
        include_archived,
        workspace,
        workspaces,
        tier,
        scope_path,
        None,
        None,
    )
}

/// Perform BM25 search with all options including tags and memory_type filters.
#[allow(clippy::too_many_arguments)]
pub fn bm25_search_complete_with_options(
    conn: &Connection,
    query: &str,
    limit: i64,
    explain: bool,
    scope: Option<&MemoryScope>,
    filter: Option<&serde_json::Value>,
    include_transcripts: bool,
    include_archived: bool,
    workspace: Option<&str>,
    workspaces: Option<&[String]>,
    tier: Option<&crate::types::MemoryTier>,
    scope_path: Option<&str>,
    tags: Option<&[String]>,
    memory_type: Option<&crate::types::MemoryType>,
) -> Result<Vec<Bm25Result>> {
    // Escape special FTS5 characters
    let escaped_query = escape_fts5_query(query);
    let now = Utc::now().to_rfc3339();

    // Keep the original join and tie order. Sorting wide payloads for every
    // FTS match is unnecessary: only rows surviving LIMIT need hydration.
    let mut sql = String::from(
        r#"
        SELECT m.id, bm25(memories_fts) as score
        FROM memories_fts fts
        JOIN memories m ON fts.rowid = m.id
        WHERE memories_fts MATCH ? AND m.valid_to IS NULL
          AND (m.expires_at IS NULL OR m.expires_at > ?)
    "#,
    );

    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(escaped_query), Box::new(now)];

    // Exclude transcript chunks by default (unless include_transcripts is true)
    if !include_transcripts {
        sql.push_str(" AND m.memory_type != 'transcript_chunk'");
    }

    // Exclude archived memories unless include_archived is true
    if !include_archived {
        sql.push_str(" AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')");
    }

    // Add advanced filter (RML-932) or fallback tags / memory_type filters
    if let Some(filter_json) = filter {
        let filter_expr = parse_filter(filter_json)?;
        let mut builder = SqlBuilder::new();
        let filter_sql = builder.build_filter(&filter_expr)?;
        sql.push_str(" AND ");
        sql.push_str(&filter_sql);
        for param in builder.take_params() {
            params.push(param);
        }
    } else {
        if let Some(tag_list) = tags {
            if !tag_list.is_empty() {
                sql.push_str(
                    " AND m.id IN (
                        SELECT mt.memory_id FROM memory_tags mt
                        JOIN tags t ON mt.tag_id = t.id
                        WHERE t.name IN (",
                );
                let placeholders: Vec<&str> = tag_list.iter().map(|_| "?").collect();
                sql.push_str(&placeholders.join(", "));
                sql.push_str("))");
                for tag in tag_list {
                    params.push(Box::new(tag.clone()));
                }
            }
        }

        if let Some(mt) = memory_type {
            sql.push_str(" AND m.memory_type = ?");
            params.push(Box::new(mt.as_str().to_string()));
        }
    }

    // Add scope filter
    if let Some(scope) = scope {
        sql.push_str(" AND m.scope_type = ?");
        params.push(Box::new(scope.scope_type().to_string()));
        if let Some(scope_id) = scope.scope_id() {
            sql.push_str(" AND m.scope_id = ?");
            params.push(Box::new(scope_id.to_string()));
        } else {
            sql.push_str(" AND m.scope_id IS NULL");
        }
    }

    // Add workspace filter (single or multiple)
    if let Some(ws) = workspace {
        sql.push_str(" AND m.workspace = ?");
        params.push(Box::new(ws.to_string()));
    } else if let Some(ws_list) = workspaces {
        if !ws_list.is_empty() {
            let placeholders: Vec<&str> = ws_list.iter().map(|_| "?").collect();
            sql.push_str(&format!(
                " AND m.workspace IN ({})",
                placeholders.join(", ")
            ));
            for ws in ws_list {
                params.push(Box::new(ws.clone()));
            }
        }
    }

    // Add tier filter
    if let Some(t) = tier {
        sql.push_str(&format!(" AND m.tier = '{}'", t.as_str()));
    }

    // Add scope_path prefix filter for hierarchical scoping.
    // Matches the exact path OR any descendant (e.g. "global/org:acme" matches
    // "global/org:acme/user:alice" via LIKE 'global/org:acme/%').
    if let Some(sp) = scope_path {
        let escaped = sp.replace('%', "\\%").replace('_', "\\_");
        sql.push_str(" AND (m.scope_path = ? OR m.scope_path LIKE ? ESCAPE '\\')");
        params.push(Box::new(sp.to_string()));
        params.push(Box::new(format!("{}/", escaped) + "%"));
    }

    sql.push_str(" ORDER BY bm25(memories_fts) LIMIT ?");
    params.push(Box::new(limit));

    let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();
    let scored = with_read_snapshot(conn, || load_scored_memories(conn, &sql, &param_refs))?;

    let mut results = Vec::with_capacity(scored.len());
    for (memory, score) in scored {
        // SQLite FTS5 bm25() returns negative scores where more negative = stronger match (e.g. -10.0 is stronger than -0.1).
        // Since all returned rows matched the FTS index, map matched results into [0.5, 1.0) monotonically,
        // ensuring even low-IDF / single-document matches pass minimum score filters while preserving ranking.
        let normalized_score = 0.5 + 0.5 * (score.abs() / (1.0 + score.abs()));

        let matched_terms = if explain {
            extract_matched_terms(query, &memory.content)
        } else {
            vec![]
        };

        let highlights = if explain {
            generate_highlights(query, &memory.content)
        } else {
            vec![]
        };

        results.push(Bm25Result {
            memory,
            score: normalized_score,
            matched_terms,
            highlights,
        });
    }

    Ok(results)
}

/// Both phases run in the caller's read snapshot. A batch lookup may
/// return rows in any order, so reconstruct the original BM25 order.
fn load_scored_memories(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<(Memory, f32)>> {
    let mut stmt = conn.prepare(sql)?;
    let ranked = stmt
        .query_map(params, |row| {
            Ok((row.get::<_, MemoryId>(0)?, row.get::<_, f32>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let ids: Vec<_> = ranked.iter().map(|&(id, _)| id).collect();
    let mut memories = load_memories_with_tags(conn, &ids)?;
    ranked
        .into_iter()
        .map(|(id, score)| {
            let memory = memories.remove(&id).ok_or_else(|| {
                EngramError::Search(format!("BM25 finalist {id} missing from the read snapshot"))
            })?;
            Ok((memory, score))
        })
        .collect()
}

/// Phrase search using FTS5 phrase queries
pub fn phrase_search(conn: &Connection, phrase: &str, limit: i64) -> Result<Vec<Bm25Result>> {
    // Wrap in quotes for exact phrase matching
    let query = format!("\"{}\"", phrase.replace('"', ""));
    bm25_search(conn, &query, limit, false)
}

/// Proximity search using NEAR operator
pub fn proximity_search(
    conn: &Connection,
    terms: &[&str],
    max_distance: i32,
    limit: i64,
) -> Result<Vec<Bm25Result>> {
    if terms.is_empty() {
        return Ok(vec![]);
    }

    let escaped_terms: Vec<String> = terms.iter().map(|t| escape_fts5_term(t)).collect();
    let query = format!("NEAR({}, {})", escaped_terms.join(" "), max_distance);
    bm25_search(conn, &query, limit, false)
}

/// Field-specific search (content:, tags:)
pub fn field_search(
    conn: &Connection,
    field: &str,
    query: &str,
    limit: i64,
) -> Result<Vec<Bm25Result>> {
    let valid_fields = ["content", "tags", "metadata"];
    if !valid_fields.contains(&field) {
        return bm25_search(conn, query, limit, false);
    }

    let field_query = format!("{}: {}", field, escape_fts5_query(query));
    bm25_search(conn, &field_query, limit, false)
}

/// Escape special FTS5 characters in query
///
/// FTS5 has several special characters and operators:
/// - Quotes: `"phrase"` for exact phrase matching
/// - Operators: `AND`, `OR`, `NOT` (case-sensitive in FTS5)
/// - Prefix: `term*` for prefix matching
/// - Column filter: `column:term`
/// - NEAR: `NEAR(term1 term2, distance)`
/// - Special chars: `(){}[]^~+-`
///
/// This function safely escapes user input to prevent FTS5 injection.
fn escape_fts5_query(query: &str) -> String {
    // Handle empty or whitespace-only input
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Handle quoted phrases - but validate they're properly closed
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() > 2 {
        // Escape any internal quotes
        let inner = &trimmed[1..trimmed.len() - 1];
        let escaped_inner = inner.replace('"', "\"\"");
        return format!("\"{}\"", escaped_inner);
    }

    // Split into terms and escape each
    trimmed
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(escape_fts5_term)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Escape a single FTS5 term
///
/// Handles all FTS5 special characters:
/// - `"` - quote (escaped by doubling)
/// - `*` - prefix wildcard
/// - `()` - grouping
/// - `{}[]` - column filter syntax
/// - `^` - boost operator
/// - `~` - NOT operator (in some contexts)
/// - `:` - column prefix
/// - `+` - required term
/// - `-` - excluded term
fn escape_fts5_term(term: &str) -> String {
    // Empty term check
    if term.is_empty() {
        return String::new();
    }

    // FTS5 special characters that need quoting
    // Note: We include all chars that have special meaning in FTS5
    let special = [
        '"', '*', '(', ')', '{', '}', '[', ']', '^', '~', ':', '+', '-',
    ];

    // Check if term needs quoting
    let needs_quotes = term
        .chars()
        .any(|c| special.contains(&c) || c.is_whitespace());

    // Also check for FTS5 boolean operators (case-sensitive)
    let is_operator = matches!(term, "AND" | "OR" | "NOT" | "NEAR");

    if needs_quotes || is_operator {
        let mut escaped = String::with_capacity(term.len() + 4);
        escaped.push('"');
        for c in term.chars() {
            if c == '"' {
                escaped.push_str("\"\""); // Double quotes to escape
            } else {
                escaped.push(c);
            }
        }
        escaped.push('"');
        escaped
    } else {
        term.to_string()
    }
}

/// Extract which query terms matched in the content
pub(super) fn extract_matched_terms(query: &str, content: &str) -> Vec<String> {
    let content_lower = content.to_lowercase();
    query
        .split_whitespace()
        .filter(|term| {
            let term_lower = term.to_lowercase();
            // Remove FTS5 operators for matching
            let clean_term =
                term_lower.trim_matches(|c| c == '"' || c == '*' || c == '+' || c == '-');
            content_lower.contains(clean_term)
        })
        .map(String::from)
        .collect()
}

/// Lowercase `text` char by char, the folding that [`original_span`] can undo.
/// `str::to_lowercase` differs: it picks the final sigma from its context.
fn lowercase_by_char(text: &str) -> String {
    let mut lowered = String::with_capacity(text.len());
    lowered.extend(text.chars().flat_map(char::to_lowercase));
    lowered
}

/// Map the non-empty byte range `lowered_start..lowered_end` of
/// `lowercase_by_char(text)` to the byte range of the ORIGINAL chars it came from.
///
/// Case folding can change byte length (`ẞ` is 3 bytes, `ß` is 2; `İ` is 2 bytes,
/// its lowercase `i̇` is 3), so an offset found in the lowercased copy is only
/// meaningful in the original through this walk. It runs once per match and
/// allocates nothing, unlike a map holding an entry for every byte.
fn original_span(text: &str, lowered_start: usize, lowered_end: usize) -> (usize, usize) {
    let mut span_start = None;
    let mut lowered_pos = 0;
    for (start, ch) in text.char_indices() {
        lowered_pos += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if span_start.is_none() && lowered_pos > lowered_start {
            span_start = Some(start);
        }
        if lowered_pos >= lowered_end {
            return (span_start.unwrap_or(start), start + ch.len_utf8());
        }
    }
    (span_start.unwrap_or(text.len()), text.len())
}

/// Generate highlight snippets from content (since FTS5 snippet() doesn't work with external content)
///
/// Matching is case-insensitive, but every offset used to cut the snippet is a
/// char boundary of the original `content` (never an offset into the lowercased
/// copy).
pub(super) fn generate_highlights(query: &str, content: &str) -> Vec<String> {
    let terms: Vec<&str> = query
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '"' || c == '*' || c == '+' || c == '-'))
        .filter(|t| !t.is_empty())
        .collect();

    if terms.is_empty() {
        return vec![];
    }

    let content_lower = lowercase_by_char(content);

    // Find the first matching term and extract context around it
    for term in &terms {
        let term_lower = lowercase_by_char(term);
        let Some(pos) = content_lower.find(&term_lower) else {
            continue;
        };
        // The range is in-bounds: `term_lower` is non-empty and matched at `pos`.
        let (match_start, match_end) = original_span(content, pos, pos + term_lower.len());

        let start = floor_char_boundary(content, match_start.saturating_sub(30));
        let end = ceil_char_boundary(content, match_end.saturating_add(30));

        // Find word boundaries
        let snippet_start = content[..start].rfind(' ').map(|p| p + 1).unwrap_or(start);
        let snippet_end = content[end..].find(' ').map(|p| end + p).unwrap_or(end);

        let mut snippet = String::new();
        if snippet_start > 0 {
            snippet.push_str("...");
        }
        snippet.push_str(content[snippet_start..snippet_end].trim());
        if snippet_end < content.len() {
            snippet.push_str("...");
        }
        return vec![snippet];
    }

    vec![]
}

/// Convert BM25 results to MatchInfo
impl Bm25Result {
    pub fn to_match_info(&self) -> MatchInfo {
        MatchInfo {
            strategy: SearchStrategy::KeywordOnly,
            matched_terms: self.matched_terms.clone(),
            highlights: self.highlights.clone(),
            semantic_score: None,
            keyword_score: Some(self.score),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // FTS5 Term Escaping Tests
    // =========================================================================

    #[test]
    fn test_escape_fts5_term_simple() {
        assert_eq!(escape_fts5_term("hello"), "hello");
        assert_eq!(escape_fts5_term("world"), "world");
        assert_eq!(escape_fts5_term("rust123"), "rust123");
    }

    #[test]
    fn test_escape_fts5_term_with_spaces() {
        assert_eq!(escape_fts5_term("hello world"), "\"hello world\"");
        assert_eq!(escape_fts5_term("  spaces  "), "\"  spaces  \"");
    }

    #[test]
    fn test_escape_fts5_term_with_quotes() {
        assert_eq!(escape_fts5_term("test\"quote"), "\"test\"\"quote\"");
        assert_eq!(escape_fts5_term("\"quoted\""), "\"\"\"quoted\"\"\"");
    }

    #[test]
    fn test_escape_fts5_term_special_chars() {
        // Prefix wildcard
        assert_eq!(escape_fts5_term("test*"), "\"test*\"");
        // Grouping
        assert_eq!(escape_fts5_term("(group)"), "\"(group)\"");
        // Column filter
        assert_eq!(escape_fts5_term("content:term"), "\"content:term\"");
        // Boost
        assert_eq!(escape_fts5_term("term^2"), "\"term^2\"");
        // Plus/minus
        assert_eq!(escape_fts5_term("+required"), "\"+required\"");
        assert_eq!(escape_fts5_term("-excluded"), "\"-excluded\"");
    }

    #[test]
    fn test_escape_fts5_term_operators() {
        // FTS5 boolean operators should be quoted to be treated as literals
        assert_eq!(escape_fts5_term("AND"), "\"AND\"");
        assert_eq!(escape_fts5_term("OR"), "\"OR\"");
        assert_eq!(escape_fts5_term("NOT"), "\"NOT\"");
        assert_eq!(escape_fts5_term("NEAR"), "\"NEAR\"");
        // Lowercase versions are not operators
        assert_eq!(escape_fts5_term("and"), "and");
        assert_eq!(escape_fts5_term("or"), "or");
    }

    #[test]
    fn test_escape_fts5_term_empty() {
        assert_eq!(escape_fts5_term(""), "");
    }

    // =========================================================================
    // FTS5 Query Escaping Tests
    // =========================================================================

    #[test]
    fn test_escape_fts5_query_simple() {
        assert_eq!(escape_fts5_query("hello world"), "hello world");
        assert_eq!(escape_fts5_query("single"), "single");
    }

    #[test]
    fn test_escape_fts5_query_quoted_phrase() {
        assert_eq!(escape_fts5_query("\"exact phrase\""), "\"exact phrase\"");
        // Internal quotes are escaped
        assert_eq!(
            escape_fts5_query("\"phrase with \"quotes\"\""),
            "\"phrase with \"\"quotes\"\"\""
        );
    }

    #[test]
    fn test_escape_fts5_query_whitespace() {
        assert_eq!(escape_fts5_query(""), "");
        assert_eq!(escape_fts5_query("   "), "");
        assert_eq!(escape_fts5_query("  hello  world  "), "hello world");
    }

    #[test]
    fn test_escape_fts5_query_injection_attempts() {
        // Attempt to inject FTS5 operators - OR gets quoted, parens in terms get quoted
        assert_eq!(
            escape_fts5_query("hello OR (drop table)"),
            "hello \"OR\" \"(drop\" \"table)\""
        );
        // Attempt to inject column filter - colon causes quoting
        assert_eq!(
            escape_fts5_query("content:malicious"),
            "\"content:malicious\""
        );
        // Attempt to use NEAR operator - NEAR( is one token, gets quoted
        assert_eq!(
            escape_fts5_query("NEAR(term1 term2, 5)"),
            "\"NEAR(term1\" term2, \"5)\""
        );
    }

    #[test]
    fn test_escape_fts5_query_real_world() {
        // Common search patterns users might enter
        assert_eq!(escape_fts5_query("user@example.com"), "user@example.com");
        assert_eq!(escape_fts5_query("file.rs"), "file.rs");
        assert_eq!(escape_fts5_query("C++"), "\"C++\"");
        assert_eq!(escape_fts5_query("node.js"), "node.js");
        assert_eq!(escape_fts5_query("@username"), "@username");
        // URL-like patterns - colon causes entire term to be quoted
        assert_eq!(
            escape_fts5_query("https://example.com"),
            "\"https://example.com\""
        );
    }

    // =========================================================================
    // Match Extraction Tests
    // =========================================================================

    #[test]
    fn test_extract_matched_terms() {
        let terms = extract_matched_terms("hello world", "Hello there, World!");
        assert!(terms.contains(&"hello".to_string()));
        assert!(terms.contains(&"world".to_string()));
    }

    #[test]
    fn test_extract_matched_terms_partial() {
        let terms = extract_matched_terms("rust programming", "Rust is a programming language");
        assert!(terms.contains(&"rust".to_string()));
        assert!(terms.contains(&"programming".to_string()));
    }

    #[test]
    fn test_extract_matched_terms_no_match() {
        let terms = extract_matched_terms("xyz abc", "Hello world");
        assert!(terms.is_empty());
    }

    // =========================================================================
    // Highlight Generation Tests
    // =========================================================================

    #[test]
    fn test_generate_highlights() {
        let highlights = generate_highlights("test", "This is a test string for testing");
        assert!(!highlights.is_empty());
        assert!(highlights[0].contains("test"));
    }

    #[test]
    fn test_generate_highlights_case_folding_changes_byte_length() {
        // `ẞ` (3 bytes) lowercases to `ß` (2 bytes): offsets from the lowercased
        // text must not be applied to the original string.
        let content = format!("{}ẞ{}target", "x".repeat(100), "a".repeat(30));
        let highlights = generate_highlights("target", &content);
        assert_eq!(highlights, vec![format!("...{}target", "a".repeat(30))]);
    }

    #[test]
    fn test_generate_highlights_lengthening_fold_keeps_char_boundaries() {
        // `İ` (2 bytes) lowercases to `i̇` (3 bytes): the lowercased text is LONGER.
        let content = format!(
            "{}İ {} target {}",
            "x".repeat(40),
            "y".repeat(5),
            "z".repeat(40)
        );
        let highlights = generate_highlights("TARGET", &content);
        assert_eq!(highlights.len(), 1);
        assert!(highlights[0].contains("target"));
        assert!(content.contains(highlights[0].trim_matches('.')));
    }

    #[test]
    fn test_generate_highlights_context_window_inside_multibyte_run() {
        // The 30-byte window edges land inside multibyte chars on both sides.
        let content = format!("{}target{}", "é".repeat(40), "é".repeat(40));
        let highlights = generate_highlights("target", &content);
        assert_eq!(highlights.len(), 1);
        assert!(highlights[0].contains("target"));
        assert!(highlights[0].starts_with("...") && highlights[0].ends_with("..."));
    }

    #[test]
    fn test_generate_highlights_no_match() {
        let highlights = generate_highlights("xyz", "Hello world");
        assert!(highlights.is_empty());
    }

    #[test]
    fn test_bm25_score_normalization_monotonicity() {
        // SQLite FTS5 returns negative raw scores where more negative = stronger match
        let strong_match_raw: f32 = -10.0;
        let moderate_match_raw: f32 = -2.0;
        let weak_match_raw: f32 = -0.1;
        let zero_idf_raw: f32 = 0.0;

        let norm = |s: f32| 0.5 + 0.5 * (s.abs() / (1.0 + s.abs()));

        let strong_norm = norm(strong_match_raw);
        let moderate_norm = norm(moderate_match_raw);
        let weak_norm = norm(weak_match_raw);
        let zero_norm = norm(zero_idf_raw);

        // Stronger matches must produce strictly higher normalized scores
        assert!(strong_norm > moderate_norm);
        assert!(moderate_norm > weak_norm);
        assert!(weak_norm > zero_norm);
        assert_eq!(zero_norm, 0.5);
        assert!(strong_norm > 0.95);
    }

    #[test]
    fn test_original_span_matches_a_per_byte_origin_map() {
        let text = "aẞİ éΣς K𝔘z";
        let mut lowered = String::new();
        let mut origin = Vec::new();
        for (start, ch) in text.char_indices() {
            for lower in ch.to_lowercase() {
                lowered.push(lower);
                origin.extend(vec![(start, start + ch.len_utf8()); lower.len_utf8()]);
            }
        }

        assert_eq!(lowercase_by_char(text), lowered);
        for start in 0..lowered.len() {
            for end in start + 1..=lowered.len() {
                assert_eq!(
                    original_span(text, start, end),
                    (origin[start].0, origin[end - 1].1),
                    "lowered range {start}..{end}"
                );
            }
        }
    }

    // =========================================================================
    // Batched Tag Loading Tests
    // =========================================================================

    mod tag_batches {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        use rusqlite::params;
        use rusqlite::trace::{TraceEvent, TraceEventCodes};

        use super::super::*;
        use crate::search::hydration::HYDRATION_CHUNK;
        use crate::storage::queries::{load_tags, memory_from_row};
        use crate::storage::Storage;
        use crate::types::{StorageConfig, StorageMode};

        const TIMESTAMP: &str = "2026-01-01T00:00:00+00:00";

        /// Insert a tagged memory without the cost of `create_memory`.
        fn insert_tagged(conn: &Connection, content: &str, tags: &[&str]) -> MemoryId {
            conn.prepare_cached(
                "INSERT INTO memories (content, workspace, created_at, updated_at)
                 VALUES (?1, 'default', ?2, ?2)",
            )
            .unwrap()
            .execute(params![content, TIMESTAMP])
            .unwrap();
            let id = conn.last_insert_rowid();
            for tag in tags {
                conn.prepare_cached("INSERT OR IGNORE INTO tags (name) VALUES (?1)")
                    .unwrap()
                    .execute([tag])
                    .unwrap();
                conn.prepare_cached(
                    "INSERT INTO memory_tags (memory_id, tag_id)
                     SELECT ?1, id FROM tags WHERE name = ?2",
                )
                .unwrap()
                .execute(params![id, tag])
                .unwrap();
            }
            id
        }

        /// Run `search` and return the SQL statements the connection started.
        fn traced<T>(storage: &Storage, search: impl FnOnce(&Connection) -> T) -> (T, Vec<String>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&log);
            let mut conn = storage.connection();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        sink.lock().unwrap().push(sql.to_string());
                    }
                }),
            )
            .unwrap();
            let output = search(&conn);
            conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
                .unwrap();
            let statements = log.lock().unwrap().clone();
            (output, statements)
        }

        fn count_containing(statements: &[String], needle: &str) -> usize {
            statements.iter().filter(|sql| sql.contains(needle)).count()
        }

        fn ids_of(hits: &[Bm25Result]) -> Vec<MemoryId> {
            hits.iter().map(|hit| hit.memory.id).collect()
        }

        fn assert_tags_match_load_tags(conn: &Connection, hits: &[Bm25Result]) {
            for hit in hits {
                assert_eq!(hit.memory.tags, load_tags(conn, hit.memory.id).unwrap());
            }
        }

        #[test]
        fn tag_statements_grow_per_batch_not_per_row() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| {
                    for i in 0..=HYDRATION_CHUNK {
                        // Neighbouring rows differ, so a misassigned tag shows up.
                        let own = format!("own-{}", i % 7);
                        insert_tagged(conn, "needle in a haystack", &["bulk", &own]);
                    }
                    Ok(())
                })
                .unwrap();

            for (limit, batches) in [(20, 1), (HYDRATION_CHUNK, 1), (HYDRATION_CHUNK + 1, 2)] {
                let (hits, statements) = traced(&storage, |conn| {
                    bm25_search(conn, "needle", limit as i64, false).unwrap()
                });
                assert_eq!(hits.len(), limit);
                assert_eq!(
                    count_containing(&statements, "memory_tags"),
                    batches,
                    "limit {limit}"
                );
                assert_eq!(
                    count_containing(&statements, "FROM memories m WHERE m.id IN"),
                    batches
                );
                assert_eq!(count_containing(&statements, "SELECT m.id, bm25("), 1);
                assert!(hits.iter().all(|hit| hit.memory.tags.len() == 2));
                assert_tags_match_load_tags(&storage.connection(), &hits);
            }
        }

        #[test]
        fn tied_finalists_match_wide_projection_before_and_after_analyze() {
            let storage = Storage::open_in_memory().unwrap();
            let conn = storage.connection();
            for i in 0..=HYDRATION_CHUNK {
                let id = insert_tagged(&conn, "needle in a haystack", &["second", "first"]);
                conn.execute(
                    "UPDATE memories SET workspace = ?1, metadata = ?2 WHERE id = ?3",
                    params![
                        if i % 3 == 0 { "other" } else { "team" },
                        format!(r#"{{"n":{i}}}"#),
                        id
                    ],
                )
                .unwrap();
            }
            for analyze in [false, true] {
                if analyze {
                    conn.execute_batch("ANALYZE").unwrap();
                }
                for limit in [
                    -1,
                    0,
                    1,
                    20,
                    HYDRATION_CHUNK as i64,
                    HYDRATION_CHUNK as i64 + 1,
                ] {
                    for workspace in [None, Some("team")] {
                        let actual = bm25_search_complete_with_options(
                            &conn, "needle", limit, true, None, None, false, false, workspace,
                            None, None, None, None, None,
                        )
                        .unwrap();
                        // Frozen pre-split projection, including its implicit tie order.
                        let mut sql = String::from("SELECT m.id,m.content,m.memory_type,m.importance,m.access_count,
                            m.created_at,m.updated_at,m.last_accessed_at,m.owner_id,m.visibility,
                            m.version,m.has_embedding,m.metadata,m.scope_type,m.scope_id,m.expires_at,
                            m.workspace,m.tier,m.lifecycle_state,m.summary_of_id,bm25(memories_fts) AS score
                            FROM memories_fts fts JOIN memories m ON fts.rowid=m.id
                            WHERE memories_fts MATCH 'needle' AND m.valid_to IS NULL
                            AND (m.expires_at IS NULL OR m.expires_at > ?1)
                            AND m.memory_type != 'transcript_chunk' AND (m.lifecycle_state IS NULL OR m.lifecycle_state != 'archived')");
                        if workspace.is_some() {
                            sql.push_str(" AND m.workspace = 'team'");
                        }
                        sql.push_str(" ORDER BY bm25(memories_fts) LIMIT ?2");
                        let mut stmt = conn.prepare(&sql).unwrap();
                        let mut rows = stmt.query(params![Utc::now().to_rfc3339(), limit]).unwrap();
                        for hit in actual {
                            let row = rows.next().unwrap().unwrap();
                            let mut memory = memory_from_row(row).unwrap();
                            memory.tags = load_tags(&conn, memory.id).unwrap();
                            let raw: f32 = row.get("score").unwrap();
                            let expected = 0.5 + 0.5 * (raw.abs() / (1.0 + raw.abs()));
                            assert_eq!(hit.score.to_bits(), expected.to_bits());
                            assert_eq!(
                                serde_json::to_value(&hit.memory).unwrap(),
                                serde_json::to_value(&memory).unwrap()
                            );
                            assert_eq!(
                                hit.matched_terms,
                                extract_matched_terms("needle", &memory.content)
                            );
                            assert_eq!(
                                hit.highlights,
                                generate_highlights("needle", &memory.content)
                            );
                        }
                        assert!(rows.next().unwrap().is_none());
                    }
                }
            }
        }

        #[test]
        fn rank_order_tags_and_explanations_are_preserved() {
            let storage = Storage::open_in_memory().unwrap();
            // Tag IDs follow first use, not the per-memory insertion order.
            let tag_sets: [&[&str]; 3] = [&["zeta", "alpha"], &["mid", "alpha", "zeta"], &[]];
            let ids: Vec<MemoryId> = storage
                .with_transaction(|conn| {
                    Ok((0..12)
                        .map(|i| {
                            // Later rows are shorter, so BM25 ranks them first.
                            let content = format!("needle{}", " filler".repeat(24 - 2 * i));
                            insert_tagged(conn, &content, tag_sets[i % tag_sets.len()])
                        })
                        .collect())
                })
                .unwrap();
            let conn = storage.connection();

            let hits = bm25_search(&conn, "needle", 50, true).unwrap();
            let best_first: Vec<MemoryId> = ids.iter().rev().copied().collect();
            assert_eq!(ids_of(&hits), best_first);
            assert!(hits.windows(2).all(|pair| pair[0].score >= pair[1].score));
            assert_tags_match_load_tags(&conn, &hits);
            for hit in &hits {
                let slot = ids.iter().position(|&id| id == hit.memory.id).unwrap();
                let expected: &[&str] = match slot % tag_sets.len() {
                    0 => &["zeta", "alpha"],
                    1 => &["zeta", "alpha", "mid"],
                    _ => &[],
                };
                assert_eq!(hit.memory.tags, expected);
                assert_eq!(hit.matched_terms, ["needle"]);
                assert_eq!(
                    hit.highlights,
                    generate_highlights("needle", &hit.memory.content)
                );
            }

            // The tag filter picks the rows; each one still carries all its tags.
            let wanted = ["mid".to_string()];
            let filtered = bm25_search_complete_with_options(
                &conn,
                "needle",
                50,
                false,
                None,
                None,
                false,
                false,
                Some("default"),
                None,
                None,
                None,
                Some(&wanted),
                None,
            )
            .unwrap();
            assert_eq!(ids_of(&filtered), [ids[10], ids[7], ids[4], ids[1]]);
            assert!(filtered
                .iter()
                .all(|hit| hit.memory.tags == ["zeta", "alpha", "mid"]));
            assert!(filtered
                .iter()
                .all(|hit| hit.matched_terms.is_empty() && hit.highlights.is_empty()));
        }

        #[test]
        fn untagged_rows_stay_empty_and_empty_results_skip_the_tag_query() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| Ok(insert_tagged(conn, "needle", &[])))
                .unwrap();
            let search = |query: &str, limit: i64| {
                traced(&storage, |conn| {
                    bm25_search(conn, query, limit, false).unwrap()
                })
            };

            let (hits, _) = search("needle", 10);
            assert_eq!(hits.len(), 1);
            assert!(hits[0].memory.tags.is_empty());

            for (query, limit) in [("absent", 10), ("needle", 0)] {
                let (hits, statements) = search(query, limit);
                assert!(hits.is_empty());
                assert_eq!(count_containing(&statements, "memory_tags"), 0);
            }
        }

        #[test]
        fn payload_and_tags_come_from_the_snapshot_that_ranked_the_rows() {
            let dir = tempfile::tempdir().unwrap();
            let config = StorageConfig {
                db_path: dir.path().join("bm25.db").to_string_lossy().to_string(),
                storage_mode: StorageMode::Local,
                cloud_uri: None,
                encrypt_cloud: false,
                confidence_half_life_days: 30.0,
                auto_sync: false,
                sync_debounce_ms: 5000,
            };
            let reader = Storage::open(config.clone()).unwrap();
            let writer = Storage::open(config).unwrap();
            let id = reader
                .with_transaction(|conn| Ok(insert_tagged(conn, "needle", &["before"])))
                .unwrap();

            // Commit from a second connection between ranking and loading any payload.
            let committed = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&committed);
            let mut conn = reader.connection();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    let TraceEvent::Stmt(_, sql) = event else {
                        return;
                    };
                    if !sql.contains("FROM memories m WHERE m.id IN") || flag.load(Ordering::SeqCst)
                    {
                        return;
                    }
                    let result = writer.with_transaction(|conn| {
                        conn.execute("UPDATE memories SET content = 'edited' WHERE id = ?1", [id])?;
                        conn.execute("DELETE FROM memory_tags WHERE memory_id = ?1", [id])?;
                        Ok(())
                    });
                    flag.store(result.is_ok(), Ordering::SeqCst);
                }),
            )
            .unwrap();
            let during = bm25_search(&conn, "needle", 5, false).unwrap();
            conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
                .unwrap();

            assert!(
                committed.load(Ordering::SeqCst),
                "the other connection must commit between ranking and hydration"
            );
            assert_eq!(during[0].memory.content, "needle");
            assert_eq!(during[0].memory.tags, ["before"]);
            assert!(conn.is_autocommit(), "the read snapshot must be closed");

            let after = bm25_search(&conn, "edited", 5, false).unwrap();
            assert!(after[0].memory.tags.is_empty());
        }

        #[test]
        fn read_snapshot_is_deferred_and_reuses_an_open_transaction() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| Ok(insert_tagged(conn, "needle", &["kept"])))
                .unwrap();
            let search = |conn: &Connection| bm25_search(conn, "needle", 5, false).unwrap();

            let (hits, statements) = traced(&storage, search);
            assert_eq!(hits.len(), 1);
            assert_eq!(count_containing(&statements, "BEGIN DEFERRED"), 1);
            assert_eq!(count_containing(&statements, "BEGIN IMMEDIATE"), 0);
            assert!(storage.connection().is_autocommit());

            storage.connection().execute_batch("BEGIN").unwrap();
            let (hits, statements) = traced(&storage, search);
            assert_eq!(hits[0].memory.tags, ["kept"]);
            assert_eq!(count_containing(&statements, "BEGIN"), 0);
            assert_eq!(count_containing(&statements, "COMMIT"), 0);
            assert!(
                !storage.connection().is_autocommit(),
                "the caller's transaction must stay open"
            );
            storage.connection().execute_batch("ROLLBACK").unwrap();
        }

        #[test]
        fn tag_errors_propagate_and_close_the_snapshot() {
            let storage = Storage::open_in_memory().unwrap();
            storage
                .with_transaction(|conn| Ok(insert_tagged(conn, "needle", &["broken"])))
                .unwrap();
            let conn = storage.connection();
            // A BLOB name cannot be read as a string.
            conn.execute("UPDATE tags SET name = x'00'", []).unwrap();

            assert!(bm25_search(&conn, "needle", 5, false).is_err());
            assert!(conn.is_autocommit(), "a failed search must not leak BEGIN");
        }
    }
}
