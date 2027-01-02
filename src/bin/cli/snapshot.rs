use clap::Subcommand;
use engram::error::{EngramError, Result};
use engram::snapshot::{LoadStrategy, SnapshotBuilder, SnapshotLoader};
use engram::storage::Storage;
use std::str::FromStr as _;

#[derive(Subcommand)]
pub(crate) enum SnapshotAction {
    /// Create a snapshot
    Create {
        /// Output path for the .egm file
        #[arg(short, long)]
        output: String,
        /// Workspace to snapshot
        #[arg(short, long)]
        workspace: Option<String>,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
    },
    /// Load a snapshot
    Load {
        /// Path to .egm file
        path: String,
        /// Load strategy: merge, replace, isolate, dry_run
        #[arg(short, long, default_value = "merge")]
        strategy: String,
        /// Target workspace
        #[arg(short = 'w', long)]
        target_workspace: Option<String>,
        /// Read the hex-encoded 32-byte AES decryption key from stdin (avoids exposing
        /// secret key material in command-line arguments per R-5.1.1)
        #[arg(long)]
        decrypt_key_stdin: bool,
        /// Hex-encoded 32-byte Ed25519 public key (required for signed snapshots)
        #[arg(long)]
        verify_key: Option<String>,
    },
    /// Inspect a snapshot
    Inspect {
        /// Path to .egm file
        path: String,
    },
}

pub(crate) fn handle(storage: &Storage, action: SnapshotAction) -> Result<()> {
    match action {
        SnapshotAction::Create {
            output,
            workspace,
            description,
        } => create(storage, output, workspace, description),
        SnapshotAction::Load {
            path,
            strategy,
            target_workspace,
            decrypt_key_stdin,
            verify_key,
        } => load(
            storage,
            path,
            strategy,
            target_workspace,
            decrypt_key_stdin,
            verify_key,
        ),
        SnapshotAction::Inspect { path } => inspect(storage, path),
    }
}

fn create(
    storage: &Storage,
    output: String,
    workspace: Option<String>,
    description: Option<String>,
) -> Result<()> {
    let path = std::path::Path::new(&output);
    storage.refuse_active_sqlite_artifact(path)?;
    let mut builder = SnapshotBuilder::new(storage.clone());
    if let Some(ws) = workspace {
        builder = builder.workspace(&ws);
    }
    if let Some(desc) = description {
        builder = builder.description(&desc);
    }
    let manifest = builder.build(path)?;
    println!(
        "Snapshot created: {} ({} memories)",
        output, manifest.memory_count
    );
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(())
}

fn parse_cli_hex_key(flag: &str, hex_str: &str) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let bytes = zeroize::Zeroizing::new(
        hex::decode(hex_str)
            .map_err(|e| EngramError::InvalidInput(format!("Invalid {flag}: {e}")))?,
    );
    if bytes.len() != 32 {
        return Err(EngramError::InvalidInput(format!(
            "Invalid {flag}: expected 32 bytes (64 hex chars), got {} bytes",
            bytes.len()
        )));
    }
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn read_decrypt_key_from_stdin() -> Result<zeroize::Zeroizing<[u8; 32]>> {
    use std::io::Read;
    let mut raw = zeroize::Zeroizing::new(String::new());
    let mut handle = std::io::stdin().take(256);
    handle.read_to_string(&mut raw).map_err(|e| {
        EngramError::InvalidInput(format!("Failed to read decryption key from stdin: {e}"))
    })?;
    // Return via `Result` (never `process::exit`) so `raw` and decoded secret buffers
    // ALWAYS run their `Zeroizing` destructors on both success and error paths.
    parse_cli_hex_key("--decrypt-key-stdin", raw.trim())
}

fn load(
    storage: &Storage,
    path: String,
    strategy: String,
    target_workspace: Option<String>,
    decrypt_key_stdin: bool,
    verify_key: Option<String>,
) -> Result<()> {
    let load_strategy = LoadStrategy::from_str(&strategy).map_err(|e| {
        EngramError::InvalidInput(format!("Invalid strategy '{}': {}", strategy, e))
    })?;
    let p = std::path::Path::new(&path);
    storage.refuse_active_sqlite_artifact(p)?;
    let decrypt_key_bytes = if decrypt_key_stdin {
        Some(read_decrypt_key_from_stdin()?)
    } else {
        None
    };
    let verify_key_bytes = verify_key
        .as_deref()
        .map(|h| parse_cli_hex_key("--verify-key", h))
        .transpose()?;
    let result = SnapshotLoader::load(
        storage,
        p,
        load_strategy,
        target_workspace.as_deref(),
        decrypt_key_bytes.as_deref(),
        verify_key_bytes.as_deref(),
    )?;
    println!(
        "Loaded {} memories, {} skipped",
        result.memories_loaded, result.memories_skipped
    );
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn inspect(storage: &Storage, path: String) -> Result<()> {
    let p = std::path::Path::new(&path);
    storage.refuse_active_sqlite_artifact(p)?;
    let info = SnapshotLoader::inspect(p)?;
    println!("Snapshot: {}", path);
    println!("  File size: {} bytes", info.file_size_bytes);
    println!("  Memories:  {}", info.manifest.memory_count);
    println!("  Entities:  {}", info.manifest.entity_count);
    println!("  Edges:     {}", info.manifest.edge_count);
    println!("  Created:   {}", info.manifest.created_at.to_rfc3339());
    if let Some(desc) = &info.manifest.description {
        println!("  Desc:      {}", desc);
    }
    println!("  Encrypted: {}", info.manifest.encrypted);
    println!("  Signed:    {}", info.manifest.signed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{handle, parse_cli_hex_key, SnapshotAction};
    use clap::Parser;
    use engram::storage::Storage;
    use engram::types::{StorageConfig, StorageMode};

    #[derive(Parser)]
    struct Wrapper {
        #[command(subcommand)]
        action: SnapshotAction,
    }

    #[test]
    fn snapshot_load_cli_accepts_stdin_key_and_rejects_argv_secret() {
        let ok = Wrapper::try_parse_from([
            "snapshot",
            "load",
            "test.egm",
            "--decrypt-key-stdin",
            "--verify-key",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ]);
        assert!(
            ok.is_ok(),
            "expected --decrypt-key-stdin + --verify-key to parse"
        );

        // R-5.1.1: passing raw AES secret in argv must not be accepted.
        let rejected = Wrapper::try_parse_from([
            "snapshot",
            "load",
            "test.egm",
            "--decrypt-key",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ]);
        assert!(
            rejected.is_err(),
            "--decrypt-key argv flag must be rejected per R-5.1.1"
        );
    }

    #[test]
    fn parse_cli_hex_key_returns_err_instead_of_exiting_process() {
        assert!(parse_cli_hex_key("--verify-key", "not-hex").is_err());
        assert!(parse_cli_hex_key("--verify-key", "abcd").is_err());
        let ok = parse_cli_hex_key(
            "--verify-key",
            "0101010101010101010101010101010101010101010101010101010101010101",
        )
        .expect("valid 32-byte hex key");
        assert_eq!(*ok, [0x01u8; 32]);
    }

    #[test]
    fn cli_snapshot_commands_refuse_live_sqlite_db_sidecars_and_symlink_alias() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("live.db");
        let storage = Storage::open(StorageConfig {
            db_path: db_path.to_string_lossy().to_string(),
            storage_mode: StorageMode::Local,
            cloud_uri: None,
            encrypt_cloud: false,
            confidence_half_life_days: 30.0,
            auto_sync: false,
            sync_debounce_ms: 5000,
        })
        .expect("open disk storage");

        let wal_path = dir.path().join("live.db-wal");
        let shm_path = dir.path().join("live.db-shm");
        let mut forbidden = vec![db_path.clone(), wal_path, shm_path];

        #[cfg(unix)]
        {
            let alias = dir.path().join("alias.egm");
            std::os::unix::fs::symlink(&db_path, &alias).expect("symlink alias");
            forbidden.push(alias);
        }

        for target in &forbidden {
            let target_str = target.to_string_lossy().to_string();
            assert!(
                handle(
                    &storage,
                    SnapshotAction::Create {
                        output: target_str.clone(),
                        workspace: None,
                        description: None,
                    }
                )
                .is_err(),
                "CLI snapshot create must refuse {}",
                target.display()
            );
            assert!(
                handle(
                    &storage,
                    SnapshotAction::Load {
                        path: target_str.clone(),
                        strategy: "dry_run".to_string(),
                        target_workspace: None,
                        decrypt_key_stdin: false,
                        verify_key: None,
                    }
                )
                .is_err(),
                "CLI snapshot load must refuse {}",
                target.display()
            );
            assert!(
                handle(&storage, SnapshotAction::Inspect { path: target_str }).is_err(),
                "CLI snapshot inspect must refuse {}",
                target.display()
            );
        }
    }
}
