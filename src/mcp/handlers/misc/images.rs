//! Image handling: upload and migrate memory images.

use serde_json::{json, Value};

use crate::mcp::handlers::HandlerContext;

pub fn memory_upload_image(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::{upload_image, ImageStorageConfig, LocalImageStorage};

    let memory_id = match params.get("memory_id").and_then(|v| v.as_i64()) {
        Some(id) => id,
        None => return json!({"error": "memory_id is required"}),
    };

    let file_path = match params.get("file_path").and_then(|v| v.as_str()) {
        Some(p) if !p.is_empty() && !p.contains('\0') => p,
        Some(_) => return json!({"error": "file_path must be non-empty and contain no null bytes"}),
        None => return json!({"error": "file_path is required"}),
    };

    if let Err(e) = ctx.storage.refuse_active_sqlite_artifact(file_path) {
        return json!({"error": e.to_string()});
    }

    // ADR #3: Enforce ENGRAM_MEDIA_BASE_DIR confinement (required on network
    // transports; defaults to <data_dir>/media for local file-backed stdio).
    let configured_base = std::env::var("ENGRAM_MEDIA_BASE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    let effective_base = match configured_base {
        Some(base) => Some(base),
        None if ctx.principal.is_some() => {
            return json!({
                "error": "ENGRAM_MEDIA_BASE_DIR must be configured for network media operations"
            });
        }
        None => {
            let db_path = ctx.storage.db_path();
            if db_path == ":memory:" {
                None
            } else {
                std::path::Path::new(db_path)
                    .parent()
                    .map(|p| p.join("media"))
            }
        }
    };
    let validated_path = if let Some(base_dir) = effective_base {
        let raw_path = std::path::Path::new(file_path);
        let candidate = if raw_path.is_relative() {
            base_dir.join(raw_path)
        } else {
            raw_path.to_path_buf()
        };
        let canonical = match std::fs::canonicalize(&candidate) {
            Ok(p) => p,
            Err(e) => return json!({"error": format!("file_path is not accessible: {e}")}),
        };
        let base = match std::fs::canonicalize(&base_dir) {
            Ok(b) => b,
            Err(e) => {
                return json!({
                    "error": format!("media base directory is not accessible: {e}")
                })
            }
        };
        if !canonical.starts_with(&base) {
            return json!({
                "error": format!("file_path '{}' is outside the allowed base directory", file_path)
            });
        }
        if let Err(e) = ctx.storage.refuse_active_sqlite_artifact(&canonical) {
            return json!({"error": e.to_string()});
        }
        canonical.to_string_lossy().into_owned()
    } else {
        file_path.to_string()
    };

    let image_index = params
        .get("image_index")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let caption = params.get("caption").and_then(|v| v.as_str());

    let config = ImageStorageConfig::default();
    let image_storage = match LocalImageStorage::new(config.local_dir) {
        Ok(s) => s,
        Err(e) => return json!({"error": format!("Failed to initialize image storage: {}", e)}),
    };

    ctx.storage
        .with_connection(|conn| {
            let image_ref = upload_image(
                conn,
                &image_storage,
                memory_id,
                &validated_path,
                image_index,
                caption,
            )?;
            Ok(json!({
                "success": true,
                "image": image_ref
            }))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

pub fn memory_migrate_images(ctx: &HandlerContext, params: Value) -> Value {
    use crate::storage::{migrate_images, ImageStorageConfig, LocalImageStorage};

    let dry_run = params
        .get("dry_run")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let config = ImageStorageConfig::default();
    let image_storage = match LocalImageStorage::new(config.local_dir) {
        Ok(s) => s,
        Err(e) => return json!({"error": format!("Failed to initialize image storage: {}", e)}),
    };

    ctx.storage
        .with_connection(|conn| {
            let result = migrate_images(conn, &image_storage, dry_run)?;
            Ok(json!(result))
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}))
}
