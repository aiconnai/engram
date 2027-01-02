//! Engram CLI
//!
//! Command-line interface for memory management.

mod args;
#[cfg(feature = "attestation")]
mod attest;
mod compress;
mod core;
mod graph;
mod interactive;
mod maintenance;
mod mcp;
mod mine;
#[cfg(feature = "onnx-embed")]
mod model;

mod palace;
mod portability;
mod routing;
mod session;
#[cfg(feature = "snapshot")]
mod snapshot;
mod util;
mod wake_up;

use clap::Parser;
use engram::error::Result;
use engram::storage::Storage;
use engram::types::{StorageConfig, StorageMode};

use args::{Cli, Commands};

fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Commands::Routing { action } = cli.command {
        return routing::handle(action);
    }

    #[cfg(feature = "onnx-embed")]
    if let Commands::Model { action } = &cli.command {
        return model::handle_model_action(action);
    }

    if let Commands::Decompress { input, file } = cli.command {
        return compress::handle_decompress(input, file);
    }

    let expanded_db_path = shellexpand::tilde(&cli.db_path).into_owned();
    let requires_write_lock = command_requires_exclusive_storage_lock(&cli.command);
    let _storage_lock = if requires_write_lock {
        Some(engram::storage::StorageLock::acquire(
            &expanded_db_path,
            "engram-cli",
        )?)
    } else {
        None
    };

    let storage = open_storage(&expanded_db_path, !requires_write_lock)?;

    match cli.command {
        Commands::Create {
            content,
            r#type,
            tags,
            importance,
        } => core::create(&storage, content, r#type, tags, importance)?,
        Commands::Get { id } => core::get(&storage, id)?,
        Commands::List {
            limit,
            tags,
            r#type,
        } => core::list(&storage, limit, tags, r#type)?,
        Commands::Search {
            query,
            limit,
            explain,
        } => core::search(&storage, query, limit, explain)?,
        Commands::Delete { id } => core::delete(&storage, id)?,
        Commands::Stats => core::stats(&storage)?,
        Commands::Mine {
            path,
            mode,
            wing,
            room,
            workspace,
            watch,
            debounce_ms,
        } => mine::handle_mine(
            &storage,
            mine::MineOptions {
                path_str: &path,
                mode: &mode,
                wing,
                room,
                workspace: &workspace,
                watch,
                debounce_ms,
            },
        )?,
        Commands::WakeUp { workspace, format } => {
            wake_up::handle_wake_up(&storage, &workspace, &format)?
        }
        Commands::Session { action } => session::handle(&storage, action)?,
        Commands::Maintenance { action } => maintenance::handle(&storage, action)?,
        Commands::Mcp { action } => mcp::handle(&storage, action)?,
        Commands::Export { action } => portability::handle_export(&storage, action)?,
        Commands::Import { action } => portability::handle_import(&storage, action)?,
        Commands::Compress {
            input,
            file,
            memory_id,
            mode,
        } => compress::handle_compress(&storage, input, file, memory_id, &mode)?,
        Commands::Decompress { .. } => {
            unreachable!("decompress command is handled before storage opens")
        }
        Commands::Palace { action } => palace::handle(&storage, action)?,
        Commands::Graph {
            format,
            output,
            max_nodes,
        } => graph::export(&storage, format, output, max_nodes)?,
        Commands::Link {
            from,
            to,
            edge_type,
        } => core::link(&storage, from, to, edge_type)?,
        Commands::Versions { id } => core::versions(&storage, id)?,
        Commands::Interactive => interactive::run(&storage)?,
        Commands::Routing { .. } => {
            unreachable!("routing commands are handled before storage opens")
        }
        #[cfg(feature = "snapshot")]
        Commands::Snapshot { action } => snapshot::handle(&storage, action)?,
        #[cfg(feature = "attestation")]
        Commands::Attest { action } => attest::handle(&storage, action)?,
        #[cfg(feature = "onnx-embed")]
        Commands::Model { .. } => unreachable!("model commands are handled before storage opens"),
    }

    Ok(())
}

fn resolve_cli_storage_mode() -> Result<StorageMode> {
    match std::env::var("ENGRAM_STORAGE_MODE") {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "" | "local" => Ok(StorageMode::Local),
            "cloud-safe" | "cloud_safe" => Ok(StorageMode::CloudSafe),
            other => Err(engram::error::EngramError::Config(format!(
                "Invalid ENGRAM_STORAGE_MODE '{other}'; expected 'local' or 'cloud-safe'"
            ))),
        },
        Err(_) => Ok(StorageMode::Local),
    }
}

fn open_storage(db_path: &str, read_only: bool) -> Result<Storage> {
    let expanded = shellexpand::tilde(db_path).to_string();
    let config = StorageConfig {
        db_path: expanded.clone(),
        storage_mode: resolve_cli_storage_mode()?,
        cloud_uri: None,
        encrypt_cloud: false,
        confidence_half_life_days: 30.0,
        auto_sync: false,
        sync_debounce_ms: 5000,
    };

    if read_only && std::path::Path::new(&expanded).exists() {
        Storage::open_readonly(config)
    } else {
        Storage::open(config)
    }
}

fn command_requires_exclusive_storage_lock(command: &Commands) -> bool {
    match command {
        Commands::Create { .. }
        | Commands::Delete { .. }
        | Commands::Link { .. }
        | Commands::Mine { .. }
        | Commands::Interactive => true,
        Commands::Session { action } => match action {
            session::SessionAction::Handoff(args) => !args.no_persist,
        },
        #[cfg(feature = "attestation")]
        Commands::Attest { action } => matches!(action, attest::AttestAction::Log { .. }),
        Commands::Maintenance { action } => match action {
            maintenance::MaintenanceAction::Status { .. } => false,
            maintenance::MaintenanceAction::Compact { apply, .. } => *apply,
            maintenance::MaintenanceAction::Rebuild { apply, .. } => *apply,
            maintenance::MaintenanceAction::QueueHygiene { apply, dry_run, .. } => {
                *apply && !*dry_run
            }
        },
        Commands::Import { action } => match action {
            portability::ImportAction::Markdown {
                confirm, dry_run, ..
            } => !portability::resolve_effective_dry_run(*confirm, *dry_run),
        },
        #[cfg(feature = "snapshot")]
        Commands::Snapshot { action } => match action {
            snapshot::SnapshotAction::Load { strategy, .. } => matches!(
                strategy.trim().parse::<engram::snapshot::LoadStrategy>(),
                Ok(parsed) if parsed != engram::snapshot::LoadStrategy::DryRun
            ),
            snapshot::SnapshotAction::Create { .. } | snapshot::SnapshotAction::Inspect { .. } => {
                false
            }
        },
        _ => false,
    }
}

#[cfg(test)]
mod lock_policy_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cli_exclusive_lock_policy_distinguishes_mutating_and_readonly_commands() {
        for readonly_argv in [
            vec!["engram", "maintenance", "status", "--json"],
            vec!["engram", "maintenance", "compact"],
            vec!["engram", "maintenance", "rebuild"],
            vec![
                "engram",
                "maintenance",
                "queue-hygiene",
                "--apply",
                "--dry-run",
            ],
            vec!["engram", "import", "markdown"],
            vec!["engram", "list"],
            vec!["engram", "get", "1"],
            vec!["engram", "stats"],
            vec!["engram", "session", "handoff", "--no-persist"],
        ] {
            let parsed = Cli::try_parse_from(&readonly_argv).expect("parse readonly argv");
            assert!(
                !command_requires_exclusive_storage_lock(&parsed.command),
                "readonly command {readonly_argv:?} must not acquire StorageLock"
            );
        }

        for mutating_argv in [
            vec!["engram", "create", "hello"],
            vec!["engram", "delete", "1"],
            vec!["engram", "link", "1", "2"],
            vec!["engram", "interactive"],
            vec!["engram", "mine", "./docs"],
            vec!["engram", "mine", "./docs", "--watch"],
            vec!["engram", "session", "handoff"],
            vec!["engram", "maintenance", "compact", "--apply"],
            vec!["engram", "maintenance", "rebuild", "--apply"],
            vec!["engram", "maintenance", "queue-hygiene", "--apply"],
            vec!["engram", "import", "markdown", "--confirm"],
        ] {
            let parsed = Cli::try_parse_from(&mutating_argv).expect("parse mutating argv");
            assert!(
                command_requires_exclusive_storage_lock(&parsed.command),
                "mutating/watch command {mutating_argv:?} must acquire StorageLock"
            );
        }

        #[cfg(feature = "snapshot")]
        {
            for dry_strategy in ["dry_run", "dryrun", "dry-run", "DRYRUN", "invalid_strategy"] {
                let parsed = Cli::try_parse_from([
                    "engram",
                    "snapshot",
                    "load",
                    "snap.egm",
                    "--strategy",
                    dry_strategy,
                ])
                .expect("parse snapshot load");
                assert!(
                    !command_requires_exclusive_storage_lock(&parsed.command),
                    "snapshot strategy '{dry_strategy}' must not acquire StorageLock before validation"
                );
            }
            for write_strategy in ["merge", "replace", "isolate"] {
                let parsed = Cli::try_parse_from([
                    "engram",
                    "snapshot",
                    "load",
                    "snap.egm",
                    "--strategy",
                    write_strategy,
                ])
                .expect("parse snapshot load write");
                assert!(
                    command_requires_exclusive_storage_lock(&parsed.command),
                    "snapshot write strategy '{write_strategy}' must acquire StorageLock"
                );
            }
        }
    }
}
