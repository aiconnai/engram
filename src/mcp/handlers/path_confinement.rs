//! Shared filesystem path confinement for snapshot and WAL replication MCP handlers (ADR #3).
//!
//! Kept unconditionally compiled (outside `#[cfg(feature = "snapshot")]`) so
//! `replication_recover` enforces identical confinement whether or not the
//! optional `snapshot` feature is enabled.

use std::path::{Path, PathBuf};

use super::HandlerContext;

/// Read `ENGRAM_SNAPSHOTS_DIR` when configured and non-empty.
///
/// Delegates to `crate::snapshot::fs_safe::configured_snapshots_base_dir` when
/// the `snapshot` feature is enabled so both modules share one implementation.
pub(crate) fn configured_snapshots_base_dir() -> Option<PathBuf> {
    #[cfg(feature = "snapshot")]
    {
        crate::snapshot::fs_safe::configured_snapshots_base_dir()
    }
    #[cfg(not(feature = "snapshot"))]
    {
        std::env::var_os("ENGRAM_SNAPSHOTS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Resolve the effective snapshot/replication confinement base directory (ADR #3):
/// - Explicit `ENGRAM_SNAPSHOTS_DIR` always takes precedence.
/// - Network callers (`ctx.principal.is_some()`, HTTP/gRPC) fail closed when
///   `ENGRAM_SNAPSHOTS_DIR` is not configured.
/// - Local stdio callers (`ctx.principal.is_none()`) backed by a disk database
///   default to `<data_dir>/snapshots` (created with 0700 on write paths).
/// - In-memory local test storages have no disk data directory and remain unconfined.
pub(crate) fn effective_snapshots_base_dir(
    ctx: &HandlerContext,
    create_default_dir: bool,
) -> Result<Option<PathBuf>, String> {
    if let Some(configured) = configured_snapshots_base_dir() {
        return Ok(Some(configured));
    }
    if ctx.principal.is_some() {
        return Err(
            "ENGRAM_SNAPSHOTS_DIR must be configured for network snapshot and replication operations"
                .to_string(),
        );
    }
    let db_path = ctx.storage.db_path();
    if db_path == ":memory:" {
        return Ok(None);
    }
    let Some(parent) = Path::new(db_path).parent() else {
        return Err(
            "Unable to determine default snapshots directory from database path".to_string(),
        );
    };
    let default_dir = parent.join("snapshots");
    if create_default_dir && !default_dir.exists() {
        std::fs::create_dir_all(&default_dir)
            .map_err(|e| format!("Failed to create default snapshots directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&default_dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(Some(default_dir))
}

/// Validate a snapshot or recovery path against traversal, final symlinks, and
/// boundary constraints under an explicit optional `base_dir`.
#[cfg(feature = "snapshot")]
pub(crate) fn validate_snapshot_path_with_base(
    path: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let loc = crate::snapshot::fs_safe::resolve_snapshot_location(Path::new(path), base_dir)
        .map_err(|e| e.to_string())?;

    // Reject any symlink on the final component (including dangling symlinks where
    // `exists()` is false) at the exact effective location.
    if let Ok(meta) = std::fs::symlink_metadata(&loc.effective_path) {
        if meta.file_type().is_symlink() {
            return Err(format!("path '{}' must not be a symbolic link", path));
        }
    }

    Ok(loc.effective_path)
}

/// Validate a recovery path against traversal, symlinks, descriptor aliases,
/// and base-directory confinement when the `snapshot` feature is not enabled.
#[cfg(not(feature = "snapshot"))]
pub(crate) fn validate_snapshot_path_with_base(
    path: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    use std::path::Component;

    let raw_path = Path::new(path);
    if path.is_empty() {
        return Err("Invalid input: path must not be empty".to_string());
    }
    if path.contains('\0') {
        return Err("Invalid input: path must not contain null bytes".to_string());
    }
    for component in raw_path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(format!(
                "Invalid input: path '{}' is outside the allowed snapshots directory",
                path
            ));
        }
    }
    if raw_path.starts_with("/dev") || raw_path.starts_with("/proc") {
        return Err(format!(
            "Invalid input: refusing to use '{}': paths under /dev and /proc are disallowed",
            path
        ));
    }

    let effective_path = if let Some(base) = base_dir {
        let canon_base = std::fs::canonicalize(base)
            .map_err(|e| format!("Invalid input: ENGRAM_SNAPSHOTS_DIR cannot be resolved: {e}"))?;
        let rel_raw = if raw_path.is_relative() {
            raw_path.to_path_buf()
        } else if let Ok(stripped) = raw_path.strip_prefix(base) {
            stripped.to_path_buf()
        } else if let Ok(stripped) = raw_path.strip_prefix(&canon_base) {
            stripped.to_path_buf()
        } else {
            return Err(format!(
                "Invalid input: path '{}' is outside the allowed snapshots directory",
                path
            ));
        };

        let mut clean_rel = PathBuf::new();
        for comp in rel_raw.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(name) => clean_rel.push(name),
                _ => {
                    return Err(format!(
                        "Invalid input: path '{}' is outside the allowed snapshots directory",
                        path
                    ));
                }
            }
        }
        if clean_rel.file_name().is_none() {
            return Err("Invalid input: path has no file name".to_string());
        }
        let candidate = canon_base.join(&clean_rel);
        // Ensure existing parent directories do not escape canon_base via symlink.
        let mut ancestor = candidate.parent();
        while let Some(dir) = ancestor {
            if dir.exists() {
                let canon_dir = std::fs::canonicalize(dir)
                    .map_err(|e| format!("Invalid input: cannot canonicalize parent: {e}"))?;
                if !canon_dir.starts_with(&canon_base) {
                    return Err(format!(
                        "Invalid input: path '{}' is outside the allowed snapshots directory",
                        path
                    ));
                }
                break;
            }
            ancestor = dir.parent();
        }
        candidate
    } else {
        let file_name = raw_path
            .file_name()
            .ok_or_else(|| "Invalid input: path has no file name".to_string())?;
        let parent = raw_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let resolved_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| {
            if parent.is_relative() {
                std::env::current_dir()
                    .map(|cwd| cwd.join(parent))
                    .unwrap_or_else(|_| parent.to_path_buf())
            } else {
                parent.to_path_buf()
            }
        });
        resolved_parent.join(file_name)
    };

    if crate::storage::active_artifacts::is_descriptor_alias_path(&effective_path) {
        return Err(format!(
            "Invalid input: refusing to use '{}': paths under /dev and /proc are disallowed",
            effective_path.display()
        ));
    }

    if let Ok(meta) = std::fs::symlink_metadata(&effective_path) {
        if meta.file_type().is_symlink() {
            return Err(format!("path '{}' must not be a symbolic link", path));
        }
    }

    Ok(effective_path)
}
