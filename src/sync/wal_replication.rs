//! SQLite WAL continuous delta replication and Point-In-Time Recovery (PITR) engine.
//!
//! Provides:
//! - 32-byte SQLite WAL header parser and serializer.
//! - Frame delta reader for extracting dirty frames appended to `.db-wal`.
//! - Compressed, SHA-256 checksummed delta package serializer.
//! - `WalReplicationStreamer` for tracking replication offsets and computing lag.
//! - `WalRecoveryEngine` (re-exported from `wal_recovery`) for point-in-time
//!   recovery replaying delta frames.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use flate2::read::{GzDecoder, GzEncoder};
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::EngramError;

use super::wal_chain::chain_step;
pub use super::wal_chain::{
    stored_checksum, validate_frame_order, validate_pack_chain, verify_header_bytes,
    wal_frame_checksum, WalChainContext,
};
pub use super::wal_recovery::{RecoveryOptions, RecoveryReport, WalRecoveryEngine};
pub use super::wal_replay_guard::{
    preflight_replay, ReplayLimits, ReplayPreflight, DEFAULT_MAX_REPLAY_TARGET_BYTES,
    MAX_ALLOWED_DB_PAGES, MAX_WAL_PAGE_SIZE, MIN_WAL_PAGE_SIZE,
};

/// SQLite WAL magic numbers
pub const WAL_MAGIC_BE: u32 = 0x377f0682;
pub const WAL_MAGIC_LE: u32 = 0x377f0683;
pub const WAL_DEFAULT_VERSION: u32 = 3007000;
pub const WAL_HEADER_SIZE: usize = 32;
pub const WAL_FRAME_HEADER_SIZE: usize = 24;

/// Errors specific to WAL replication and recovery.
#[derive(Debug, thiserror::Error)]
pub enum WalReplicationError {
    #[error("Invalid WAL header: {0}")]
    InvalidHeader(String),
    #[error("Invalid WAL frame at index {index}: {reason}")]
    InvalidFrame { index: u32, reason: String },
    #[error("Checksum mismatch: expected {expected}, calculated {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("Decompression failed: {0}")]
    DecompressionFailed(String),
    #[error("Serialization failed: {0}")]
    SerializationFailed(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Database integrity check failed: {0}")]
    IntegrityCheckFailed(String),
    #[error("Recovery error: {0}")]
    RecoveryError(String),
    #[error("Replay budget exceeded: {0}")]
    ReplayBudgetExceeded(String),
    #[error("Replication error: {0}")]
    Other(String),
}

impl From<WalReplicationError> for EngramError {
    fn from(err: WalReplicationError) -> Self {
        EngramError::Sync(err.to_string())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. SQLite WAL Checksum Algorithm & Header Parser
// ─────────────────────────────────────────────────────────────────────────────

/// Compute SQLite WAL checksum over an 8-byte aligned buffer.
///
/// SQLite WAL checksum treats bytes as pairs of 32-bit integers and computes:
/// `s1 += x + s2; s2 += y + s1;`
pub fn compute_wal_checksum(data: &[u8], is_le: bool, initial: (u32, u32)) -> (u32, u32) {
    let mut s1 = initial.0;
    let mut s2 = initial.1;
    let pairs = data.len() / 8;
    for i in 0..pairs {
        let chunk = &data[i * 8..(i + 1) * 8];
        let x = if is_le {
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        } else {
            u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        };
        let y = if is_le {
            u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]])
        } else {
            u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]])
        };
        s1 = s1.wrapping_add(x).wrapping_add(s2);
        s2 = s2.wrapping_add(y).wrapping_add(s1);
    }
    (s1, s2)
}

/// Parsed 32-byte SQLite WAL file header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalHeader {
    pub magic: u32,
    pub version: u32,
    pub page_size: u32,
    pub checkpoint_seq: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub checksum1: u32,
    pub checksum2: u32,
    pub is_little_endian_checksum: bool,
}

impl WalHeader {
    /// Create a new WAL header with valid checksums for a given page size and salt.
    pub fn new(page_size: u32, checkpoint_seq: u32, salt1: u32, salt2: u32) -> Self {
        let magic = WAL_MAGIC_BE;
        let version = WAL_DEFAULT_VERSION;
        let mut raw = [0u8; 24];
        raw[0..4].copy_from_slice(&magic.to_be_bytes());
        raw[4..8].copy_from_slice(&version.to_be_bytes());
        let page_size_raw = if page_size == 65536 { 1u32 } else { page_size };
        raw[8..12].copy_from_slice(&page_size_raw.to_be_bytes());
        raw[12..16].copy_from_slice(&checkpoint_seq.to_be_bytes());
        raw[16..20].copy_from_slice(&salt1.to_be_bytes());
        raw[20..24].copy_from_slice(&salt2.to_be_bytes());

        let (checksum1, checksum2) = compute_wal_checksum(&raw, false, (0, 0));

        Self {
            magic,
            version,
            page_size,
            checkpoint_seq,
            salt1,
            salt2,
            checksum1,
            checksum2,
            is_little_endian_checksum: false,
        }
    }

    /// Parse a 32-byte WAL header from raw bytes.
    pub fn parse(bytes: &[u8]) -> std::result::Result<Self, WalReplicationError> {
        if bytes.len() < WAL_HEADER_SIZE {
            return Err(WalReplicationError::InvalidHeader(format!(
                "Expected at least {} bytes, got {}",
                WAL_HEADER_SIZE,
                bytes.len()
            )));
        }

        let magic = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let is_le = match magic {
            WAL_MAGIC_BE => false,
            WAL_MAGIC_LE => true,
            other => {
                return Err(WalReplicationError::InvalidHeader(format!(
                    "Invalid WAL magic number: 0x{:08x} (expected 0x{:08x} or 0x{:08x})",
                    other, WAL_MAGIC_BE, WAL_MAGIC_LE
                )));
            }
        };

        let version = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let raw_page_size = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        // SQLite represents 65536 as 1 in WAL/DB header
        let page_size = if raw_page_size == 1 {
            65536
        } else {
            raw_page_size
        };

        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(WalReplicationError::InvalidHeader(format!(
                "Invalid page size: {} (must be power of 2 between 512 and 65536)",
                page_size
            )));
        }

        let checkpoint_seq = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let salt1 = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let salt2 = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);

        let (checksum1, checksum2) = if is_le {
            (
                u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
                u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
            )
        } else {
            (
                u32::from_be_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
                u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
            )
        };

        Ok(Self {
            magic,
            version,
            page_size,
            checkpoint_seq,
            salt1,
            salt2,
            checksum1,
            checksum2,
            is_little_endian_checksum: is_le,
        })
    }

    /// Serialize header to 32-byte array.
    pub fn serialize(&self) -> [u8; WAL_HEADER_SIZE] {
        let mut buf = [0u8; WAL_HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.magic.to_be_bytes());
        buf[4..8].copy_from_slice(&self.version.to_be_bytes());
        let page_size_raw = if self.page_size == 65536 {
            1u32
        } else {
            self.page_size
        };
        buf[8..12].copy_from_slice(&page_size_raw.to_be_bytes());
        buf[12..16].copy_from_slice(&self.checkpoint_seq.to_be_bytes());
        buf[16..20].copy_from_slice(&self.salt1.to_be_bytes());
        buf[20..24].copy_from_slice(&self.salt2.to_be_bytes());

        if self.is_little_endian_checksum {
            buf[24..28].copy_from_slice(&self.checksum1.to_le_bytes());
            buf[28..32].copy_from_slice(&self.checksum2.to_le_bytes());
        } else {
            buf[24..28].copy_from_slice(&self.checksum1.to_be_bytes());
            buf[28..32].copy_from_slice(&self.checksum2.to_be_bytes());
        }

        buf
    }

    /// Verify checksum of the header's first 24 bytes against checksum1 and checksum2.
    pub fn verify_checksum(&self, raw_header_bytes: &[u8]) -> bool {
        if raw_header_bytes.len() < 24 {
            return false;
        }
        let (c1, c2) = compute_wal_checksum(
            &raw_header_bytes[0..24],
            self.is_little_endian_checksum,
            (0, 0),
        );
        c1 == self.checksum1 && c2 == self.checksum2
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. WAL Frame Structure & Delta Reader
// ─────────────────────────────────────────────────────────────────────────────

/// Represents a single WAL page frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalFrame {
    /// 1-based frame index within the WAL file
    pub frame_index: u32,
    /// Target 1-based database page number
    pub page_number: u32,
    /// Size of the database in pages after commit (> 0 for commit frames)
    pub db_size_pages: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub checksum1: u32,
    pub checksum2: u32,
    /// Raw page content (length equals WAL page_size)
    pub data: Vec<u8>,
}

impl WalFrame {
    /// Returns true if this frame represents a transaction commit.
    pub fn is_commit(&self) -> bool {
        self.db_size_pages > 0
    }

    /// Parse a single WAL frame from raw bytes.
    pub fn parse(
        bytes: &[u8],
        frame_index: u32,
        page_size: u32,
        is_le: bool,
    ) -> std::result::Result<Self, WalReplicationError> {
        let expected_size = WAL_FRAME_HEADER_SIZE + page_size as usize;
        if bytes.len() < expected_size {
            return Err(WalReplicationError::InvalidFrame {
                index: frame_index,
                reason: format!(
                    "Frame buffer too short: expected {} bytes, got {}",
                    expected_size,
                    bytes.len()
                ),
            });
        }

        let page_number = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if page_number == 0 {
            return Err(WalReplicationError::InvalidFrame {
                index: frame_index,
                reason: "page_number must be >= 1 (SQLite pages are 1-based)".to_string(),
            });
        }
        let db_size_pages = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let salt1 = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let salt2 = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);

        let (checksum1, checksum2) = if is_le {
            (
                u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
                u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            )
        } else {
            (
                u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
                u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            )
        };

        let data = bytes[WAL_FRAME_HEADER_SIZE..expected_size].to_vec();

        Ok(Self {
            frame_index,
            page_number,
            db_size_pages,
            salt1,
            salt2,
            checksum1,
            checksum2,
            data,
        })
    }

    /// Serialize frame header and data into binary format.
    pub fn serialize(&self, is_le: bool) -> Vec<u8> {
        let mut buf = Vec::with_capacity(WAL_FRAME_HEADER_SIZE + self.data.len());
        buf.extend_from_slice(&self.page_number.to_be_bytes());
        buf.extend_from_slice(&self.db_size_pages.to_be_bytes());
        buf.extend_from_slice(&self.salt1.to_be_bytes());
        buf.extend_from_slice(&self.salt2.to_be_bytes());

        if is_le {
            buf.extend_from_slice(&self.checksum1.to_le_bytes());
            buf.extend_from_slice(&self.checksum2.to_le_bytes());
        } else {
            buf.extend_from_slice(&self.checksum1.to_be_bytes());
            buf.extend_from_slice(&self.checksum2.to_be_bytes());
        }

        buf.extend_from_slice(&self.data);
        buf
    }
}

/// Extracted delta containing WAL header and dirty frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalDelta {
    pub header: WalHeader,
    pub start_frame: u32,
    pub end_frame: u32,
    pub total_wal_frames: u32,
    pub checkpoint_seq: u32,
    pub frames: Vec<WalFrame>,
    /// Stored running checksum preceding `start_frame` (seed of the chain),
    /// when the reader verified the chain up to that point.
    #[serde(default)]
    pub chain_seed: Option<(u32, u32)>,
}

/// Extracts delta frames from a `.db-wal` file.
pub struct WalDeltaReader;

impl WalDeltaReader {
    /// Read and parse WAL header from file.
    pub fn read_header(wal_path: &Path) -> std::result::Result<WalHeader, WalReplicationError> {
        let mut file = File::open(wal_path)?;
        let mut buf = [0u8; WAL_HEADER_SIZE];
        file.read_exact(&mut buf)?;
        WalHeader::parse(&buf)
    }

    /// Extract dirty frames from a WAL file starting after `from_frame` (1-indexed).
    pub fn extract_delta_frames(
        wal_path: &Path,
        from_frame: u32,
        max_frames: Option<usize>,
    ) -> std::result::Result<WalDelta, WalReplicationError> {
        if !wal_path.exists() {
            return Err(WalReplicationError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("WAL file does not exist: {}", wal_path.display()),
            )));
        }

        let bytes = fs::read(wal_path)?;
        Self::extract_delta_frames_from_bytes(&bytes, from_frame, max_frames)
    }

    /// Extract dirty frames from raw WAL bytes.
    ///
    /// Follows SQLite's recovery semantics: the header checksum must verify
    /// (otherwise `InvalidHeader`), and the valid WAL ends at the first frame
    /// whose salts or checksum chain do not match. Frames after that point
    /// (stale or torn writes) are never returned. The chain verifies integrity
    /// of the WAL bytes, not authenticity of whoever produced them.
    pub fn extract_delta_frames_from_bytes(
        bytes: &[u8],
        from_frame: u32,
        max_frames: Option<usize>,
    ) -> std::result::Result<WalDelta, WalReplicationError> {
        if bytes.len() < WAL_HEADER_SIZE {
            return Err(WalReplicationError::InvalidHeader(format!(
                "Buffer too short for WAL header: {} bytes",
                bytes.len()
            )));
        }

        let header = WalHeader::parse(&bytes[0..WAL_HEADER_SIZE])?;
        let header_seed = verify_header_bytes(&bytes[0..WAL_HEADER_SIZE])?;
        let frame_size = WAL_FRAME_HEADER_SIZE + header.page_size as usize;
        let total_frames =
            u32::try_from((bytes.len() - WAL_HEADER_SIZE) / frame_size).unwrap_or(u32::MAX);
        let max_frames = max_frames.unwrap_or(usize::MAX);

        let mut frames = Vec::new();
        let mut running = header_seed;
        let mut chain_seed = (from_frame == 0).then_some(header_seed);
        for idx in 1..=total_frames {
            if frames.len() >= max_frames {
                break;
            }
            let offset = WAL_HEADER_SIZE + (idx as usize - 1) * frame_size;
            let frame = WalFrame::parse(
                &bytes[offset..offset + frame_size],
                idx,
                header.page_size,
                header.is_little_endian_checksum,
            )?;

            // Salt mismatch: frame belongs to an older checkpoint cycle.
            if frame.salt1 != header.salt1 || frame.salt2 != header.salt2 {
                break;
            }
            // Chain mismatch: end of the valid WAL (torn or stale frame).
            let Some(next) = chain_step(&frame, header.magic, running) else {
                break;
            };
            running = next;
            if idx == from_frame {
                chain_seed = Some(running);
            }
            if idx > from_frame {
                frames.push(frame);
            }
        }

        let actual_start = frames.first().map(|f| f.frame_index).unwrap_or(from_frame);
        let actual_end = frames.last().map(|f| f.frame_index).unwrap_or(from_frame);

        Ok(WalDelta {
            header: header.clone(),
            start_frame: actual_start,
            end_frame: actual_end,
            total_wal_frames: total_frames,
            checkpoint_seq: header.checkpoint_seq,
            frames,
            chain_seed,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Compressed, Checksummed Delta Pack Serializer
// ─────────────────────────────────────────────────────────────────────────────

/// Compressed, checksummed package containing WAL delta frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalDeltaPack {
    /// Unique identifier for this delta pack
    pub pack_id: String,
    /// Optional logical database/workspace identifier
    pub db_identifier: Option<String>,
    pub checkpoint_seq: u32,
    pub start_frame: u32,
    pub end_frame: u32,
    pub frame_count: usize,
    pub page_size: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub created_at: DateTime<Utc>,
    pub compressed: bool,
    /// Hex-encoded SHA-256 checksum of the payload
    pub checksum_sha256: String,
    /// Serialized (and optionally gzip-compressed) frames payload
    pub payload: Vec<u8>,
    /// SQLite checksum-chain context required to verify frames at replay.
    /// Packs without it (pre-C2 format) are refused by recovery.
    #[serde(default)]
    pub chain: Option<WalChainContext>,
}

impl WalDeltaPack {
    /// Create and serialize a new delta package from a `WalDelta`.
    pub fn pack(
        delta: &WalDelta,
        compress: bool,
        db_identifier: Option<String>,
    ) -> std::result::Result<Self, WalReplicationError> {
        let raw_json = serde_json::to_vec(&delta.frames).map_err(|e| {
            WalReplicationError::SerializationFailed(format!("Failed to serialize frames: {}", e))
        })?;

        let payload = if compress {
            let mut encoder = GzEncoder::new(&raw_json[..], Compression::default());
            let mut compressed_buf = Vec::new();
            encoder.read_to_end(&mut compressed_buf).map_err(|e| {
                WalReplicationError::SerializationFailed(format!("Compression failed: {}", e))
            })?;
            compressed_buf
        } else {
            raw_json
        };

        let mut hasher = Sha256::new();
        hasher.update(&payload);
        let checksum_sha256 = hex::encode(hasher.finalize());

        let created_at = Utc::now();
        let pack_id = format!(
            "wal-pack-seq{}-f{}-f{}-{}",
            delta.checkpoint_seq,
            delta.start_frame,
            delta.end_frame,
            created_at.timestamp_millis()
        );

        Ok(Self {
            pack_id,
            db_identifier,
            checkpoint_seq: delta.checkpoint_seq,
            start_frame: delta.start_frame,
            end_frame: delta.end_frame,
            frame_count: delta.frames.len(),
            page_size: delta.header.page_size,
            salt1: delta.header.salt1,
            salt2: delta.header.salt2,
            created_at,
            compressed: compress,
            checksum_sha256,
            payload,
            chain: Self::chain_context(delta),
        })
    }

    /// Chain context for a delta: the reader's verified seed, or the header
    /// checksum when the delta starts at frame 1. `None` makes the pack
    /// unreplayable (recovery refuses packs it cannot verify).
    fn chain_context(delta: &WalDelta) -> Option<WalChainContext> {
        let header = &delta.header;
        let seed = delta.chain_seed.or_else(|| {
            (delta.start_frame == 1).then(|| {
                let le = header.is_little_endian_checksum;
                (
                    stored_checksum(header.checksum1, le),
                    stored_checksum(header.checksum2, le),
                )
            })
        })?;
        Some(WalChainContext {
            magic: header.magic,
            seed,
        })
    }

    /// Verify the SHA-256 checksum of this package payload.
    ///
    /// This is an integrity check only: it does not authenticate the emitter.
    pub fn verify_checksum(&self) -> std::result::Result<(), WalReplicationError> {
        let mut hasher = Sha256::new();
        hasher.update(&self.payload);
        let actual = hex::encode(hasher.finalize());
        if actual != self.checksum_sha256 {
            return Err(WalReplicationError::ChecksumMismatch {
                expected: self.checksum_sha256.clone(),
                actual,
            });
        }
        Ok(())
    }

    /// Unpack and deserialize frames contained in this package.
    pub fn unpack_frames(&self) -> std::result::Result<Vec<WalFrame>, WalReplicationError> {
        Self::unpack_frames_with_limit(self, Self::DEFAULT_MAX_DECOMPRESSED_BYTES)
    }

    /// Default per-pack decompression limit (64 MiB).
    pub(crate) const DEFAULT_MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

    /// Unpack frames with a configurable decompression byte limit.
    fn unpack_frames_with_limit(
        &self,
        max_decompressed_bytes: u64,
    ) -> std::result::Result<Vec<WalFrame>, WalReplicationError> {
        match self.unpack_frames_counted(max_decompressed_bytes)? {
            Some((frames, _)) => Ok(frames),
            None => Err(WalReplicationError::DecompressionFailed(format!(
                "Decompressed payload exceeds {} byte limit",
                max_decompressed_bytes
            ))),
        }
    }

    /// Unpack frames, returning them with the decoded payload size, or
    /// `None` when the decoded payload would exceed `max_decoded_bytes`
    /// (decoding stops at `max_decoded_bytes + 1`; uncompressed payloads are
    /// measured directly).
    pub(crate) fn unpack_frames_counted(
        &self,
        max_decoded_bytes: u64,
    ) -> std::result::Result<Option<(Vec<WalFrame>, u64)>, WalReplicationError> {
        use std::io::Read;

        self.verify_checksum()?;

        let raw_json = if self.compressed {
            let decoder = GzDecoder::new(&self.payload[..]);
            let mut limited = decoder.take(max_decoded_bytes.saturating_add(1));
            let mut decompressed = Vec::new();
            limited.read_to_end(&mut decompressed).map_err(|e| {
                WalReplicationError::DecompressionFailed(format!("Decompression failed: {}", e))
            })?;
            decompressed
        } else {
            self.payload.clone()
        };
        let decoded_len = raw_json.len() as u64;
        if decoded_len > max_decoded_bytes {
            return Ok(None);
        }

        let frames: Vec<WalFrame> = serde_json::from_slice(&raw_json).map_err(|e| {
            WalReplicationError::SerializationFailed(format!("Failed to deserialize frames: {}", e))
        })?;

        Ok(Some((frames, decoded_len)))
    }

    /// Serialize the entire package to bytes (JSON format).
    pub fn to_bytes(&self) -> std::result::Result<Vec<u8>, WalReplicationError> {
        serde_json::to_vec(self).map_err(|e| {
            WalReplicationError::SerializationFailed(format!("Package serialization failed: {}", e))
        })
    }

    /// Deserialize a package from bytes.
    pub fn from_bytes(bytes: &[u8]) -> std::result::Result<Self, WalReplicationError> {
        serde_json::from_slice(bytes).map_err(|e| {
            WalReplicationError::SerializationFailed(format!(
                "Package deserialization failed: {}",
                e
            ))
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. WalReplicationStreamer: Lag Computation & Replication Offsets
// ─────────────────────────────────────────────────────────────────────────────

/// Replication lag metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicationLag {
    pub db_path: String,
    pub wal_path: String,
    pub wal_exists: bool,
    pub total_wal_frames: u32,
    pub last_replicated_frame: u32,
    pub unreplicated_frames: u32,
    pub unreplicated_bytes: u64,
    pub checkpoint_seq: u32,
    pub is_synced: bool,
    pub last_replicated_at: Option<DateTime<Utc>>,
}

/// Comprehensive replication status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicationStatus {
    pub status: String,
    pub wal_path: String,
    pub lag: ReplicationLag,
    pub total_packs_replicated: u64,
    pub total_bytes_replicated: u64,
    pub last_pack_id: Option<String>,
    pub last_error: Option<String>,
}

/// Streamer tracking SQLite WAL offsets and managing delta flushes.
pub struct WalReplicationStreamer {
    db_path: PathBuf,
    wal_path: PathBuf,
    last_replicated_frame: u32,
    last_checkpoint_seq: u32,
    last_salt: (u32, u32),
    /// True once a WAL header has been observed. `last_checkpoint_seq == 0` is a
    /// legitimate value (never checkpointed), so it cannot double as "no baseline".
    baseline_seen: bool,
    last_replicated_at: Option<DateTime<Utc>>,
    total_packs_replicated: u64,
    total_bytes_replicated: u64,
    last_pack_id: Option<String>,
    last_error: Option<String>,
    compress: bool,
    db_identifier: Option<String>,
}

impl WalReplicationStreamer {
    /// Create a new replication streamer for a given SQLite database path.
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        let db_path = db_path.into();
        let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
        Self {
            db_path,
            wal_path,
            last_replicated_frame: 0,
            last_checkpoint_seq: 0,
            last_salt: (0, 0),
            baseline_seen: false,
            last_replicated_at: None,
            total_packs_replicated: 0,
            total_bytes_replicated: 0,
            last_pack_id: None,
            last_error: None,
            compress: true,
            db_identifier: None,
        }
    }

    /// Enable or disable compression for delta packages.
    pub fn with_compression(mut self, compress: bool) -> Self {
        self.compress = compress;
        self
    }

    /// Attach a logical database / workspace identifier.
    pub fn with_identifier(mut self, identifier: impl Into<String>) -> Self {
        self.db_identifier = Some(identifier.into());
        self
    }

    /// Reset the replication frame pointer.
    ///
    /// Only the frame number is restored; the WAL generation identity
    /// (checkpoint sequence and salts) is not. After a restart this is a safe
    /// resume only if the WAL was not checkpointed/reset while the process was
    /// down; otherwise frames of the new generation numbered below `frame`
    /// would be skipped. When in doubt resume from frame 0 and de-duplicate
    /// downstream.
    pub fn reset_offset(&mut self, frame: u32) {
        self.last_replicated_frame = frame;
    }

    /// Compute current replication lag metrics.
    pub fn compute_lag(&self) -> std::result::Result<ReplicationLag, WalReplicationError> {
        let db_path_str = self.db_path.to_string_lossy().to_string();
        let wal_path_str = self.wal_path.to_string_lossy().to_string();

        if !self.wal_path.exists() {
            return Ok(ReplicationLag {
                db_path: db_path_str,
                wal_path: wal_path_str,
                wal_exists: false,
                total_wal_frames: 0,
                last_replicated_frame: self.last_replicated_frame,
                unreplicated_frames: 0,
                unreplicated_bytes: 0,
                checkpoint_seq: self.last_checkpoint_seq,
                is_synced: true,
                last_replicated_at: self.last_replicated_at,
            });
        }

        let metadata = fs::metadata(&self.wal_path)?;
        let file_len = metadata.len();
        if file_len < WAL_HEADER_SIZE as u64 {
            return Ok(ReplicationLag {
                db_path: db_path_str,
                wal_path: wal_path_str,
                wal_exists: true,
                total_wal_frames: 0,
                last_replicated_frame: self.last_replicated_frame,
                unreplicated_frames: 0,
                unreplicated_bytes: 0,
                checkpoint_seq: self.last_checkpoint_seq,
                is_synced: true,
                last_replicated_at: self.last_replicated_at,
            });
        }

        let header = WalDeltaReader::read_header(&self.wal_path)?;
        let frame_size = WAL_FRAME_HEADER_SIZE + header.page_size as usize;
        let total_frames = ((file_len as usize - WAL_HEADER_SIZE) / frame_size) as u32;

        let unreplicated_frames = total_frames.saturating_sub(self.last_replicated_frame);
        let unreplicated_bytes = (unreplicated_frames as u64) * (frame_size as u64);
        let is_synced = unreplicated_frames == 0;

        Ok(ReplicationLag {
            db_path: db_path_str,
            wal_path: wal_path_str,
            wal_exists: true,
            total_wal_frames: total_frames,
            last_replicated_frame: self.last_replicated_frame,
            unreplicated_frames,
            unreplicated_bytes,
            checkpoint_seq: header.checkpoint_seq,
            is_synced,
            last_replicated_at: self.last_replicated_at,
        })
    }

    /// Retrieve full replication status summary.
    pub fn status(&self) -> std::result::Result<ReplicationStatus, WalReplicationError> {
        let lag = self.compute_lag()?;
        let status = if !lag.wal_exists {
            "idle".to_string()
        } else if lag.is_synced {
            "synced".to_string()
        } else {
            "lagging".to_string()
        };

        Ok(ReplicationStatus {
            status,
            wal_path: self.wal_path.to_string_lossy().to_string(),
            lag,
            total_packs_replicated: self.total_packs_replicated,
            total_bytes_replicated: self.total_bytes_replicated,
            last_pack_id: self.last_pack_id.clone(),
            last_error: self.last_error.clone(),
        })
    }

    /// Extract new dirty frames into a delta package WITHOUT advancing the
    /// replication offset. Call [`Self::ack_delta`] after durable downstream
    /// delivery so transient send failures do not skip frames.
    pub fn prepare_delta(
        &mut self,
    ) -> std::result::Result<Option<(WalDeltaPack, WalDeltaAck)>, WalReplicationError> {
        if !self.wal_path.exists() {
            return Ok(None);
        }

        // A WAL shorter than its header (e.g. just truncated by a checkpoint)
        // holds no frames: nothing to replicate, and not an error. The next
        // generation is detected by its new salts / checkpoint sequence.
        match fs::metadata(&self.wal_path) {
            Ok(m) if m.len() < WAL_HEADER_SIZE as u64 => return Ok(None),
            Ok(_) => {}
            Err(e) => {
                let e = WalReplicationError::from(e);
                self.last_error = Some(e.to_string());
                return Err(e);
            }
        }

        let header = match WalDeltaReader::read_header(&self.wal_path) {
            Ok(h) => h,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return Err(e);
            }
        };

        let generation_reset = self.baseline_seen
            && (header.checkpoint_seq != self.last_checkpoint_seq
                || (header.salt1, header.salt2) != self.last_salt);
        let from_frame = if generation_reset {
            0
        } else {
            self.last_replicated_frame
        };

        let delta = match WalDeltaReader::extract_delta_frames(&self.wal_path, from_frame, None) {
            Ok(d) => d,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return Err(e);
            }
        };

        if delta.frames.is_empty() {
            return Ok(None);
        }

        let pack = match WalDeltaPack::pack(&delta, self.compress, self.db_identifier.clone()) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return Err(e);
            }
        };

        let ack = WalDeltaAck {
            end_frame: delta.end_frame,
            checkpoint_seq: header.checkpoint_seq,
            salt: (header.salt1, header.salt2),
            payload_bytes: pack.payload.len() as u64,
            pack_id: pack.pack_id.clone(),
        };
        Ok(Some((pack, ack)))
    }

    /// Commit the replication offset for a delta returned by [`Self::prepare_delta`]
    /// once downstream delivery has been acknowledged.
    pub fn ack_delta(&mut self, ack: WalDeltaAck) {
        self.baseline_seen = true;
        self.last_checkpoint_seq = ack.checkpoint_seq;
        self.last_salt = ack.salt;
        self.last_replicated_frame = ack.end_frame;
        self.last_replicated_at = Some(Utc::now());
        self.total_packs_replicated += 1;
        self.total_bytes_replicated += ack.payload_bytes;
        self.last_pack_id = Some(ack.pack_id);
        self.last_error = None;
    }

    /// Extract new dirty frames, create a delta package, and advance replication offset.
    #[deprecated(
        note = "use prepare_delta + ack_delta for two-phase durability before advancing the replication cursor"
    )]
    pub fn flush_delta(
        &mut self,
    ) -> std::result::Result<Option<WalDeltaPack>, WalReplicationError> {
        match self.prepare_delta()? {
            Some((pack, ack)) => {
                self.ack_delta(ack);
                Ok(Some(pack))
            }
            None => Ok(None),
        }
    }
}

/// Acknowledgement token returned by [`WalReplicationStreamer::prepare_delta`].
/// Passing it to [`WalReplicationStreamer::ack_delta`] advances the streamer's
/// committed frame offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalDeltaAck {
    pub end_frame: u32,
    pub checkpoint_seq: u32,
    pub salt: (u32, u32),
    pub payload_bytes: u64,
    pub pack_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_walframe_parse_page_zero() {
        // Create a frame buffer with page_number = 0
        let page_size: u32 = 4096;
        let mut bytes = vec![0u8; WAL_FRAME_HEADER_SIZE + page_size as usize];
        // page_number = 0 (big-endian)
        bytes[0..4].copy_from_slice(&0u32.to_be_bytes());
        // db_size_pages = 1
        bytes[4..8].copy_from_slice(&1u32.to_be_bytes());

        let result = WalFrame::parse(&bytes, 1, page_size, false);
        assert!(result.is_err());
        match result.unwrap_err() {
            WalReplicationError::InvalidFrame { index, reason } => {
                assert_eq!(index, 1);
                assert!(reason.contains("page_number"));
            }
            other => panic!("Expected InvalidFrame, got: {:?}", other),
        }
    }

    #[test]
    fn test_walframe_parse_valid_page() {
        let page_size: u32 = 4096;
        let mut bytes = vec![0u8; WAL_FRAME_HEADER_SIZE + page_size as usize];
        // page_number = 1 (valid)
        bytes[0..4].copy_from_slice(&1u32.to_be_bytes());
        bytes[4..8].copy_from_slice(&0u32.to_be_bytes());

        let result = WalFrame::parse(&bytes, 1, page_size, false);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().page_number, 1);
    }

    #[test]
    fn test_unpack_frames_decompression_bomb_rejected() {
        use flate2::write::GzEncoder;
        use sha2::{Digest, Sha256};
        use std::io::Write;

        // Create a JSON payload of ~2 KiB (well above a tiny limit we'll set)
        let frame = WalFrame {
            frame_index: 1,
            page_number: 1,
            db_size_pages: 0,
            salt1: 0,
            salt2: 0,
            checksum1: 0,
            checksum2: 0,
            data: vec![0u8; 512],
        };
        let frames = vec![frame; 4]; // ~2 KiB of JSON when serialized
        let raw_json = serde_json::to_vec(&frames).unwrap();

        // Compress the payload
        let mut encoder = GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw_json).unwrap();
        let compressed = encoder.finish().unwrap();

        // Compute checksum
        let mut hasher = Sha256::new();
        hasher.update(&compressed);
        let checksum = hex::encode(hasher.finalize());

        let pack = WalDeltaPack {
            pack_id: "test-bomb".to_string(),
            db_identifier: None,
            checkpoint_seq: 1,
            start_frame: 1,
            end_frame: 4,
            frame_count: 4,
            page_size: 4096,
            salt1: 0,
            salt2: 0,
            created_at: chrono::Utc::now(),
            compressed: true,
            checksum_sha256: checksum,
            payload: compressed,
            chain: None,
        };

        // Normal unpack should succeed (within 64 MiB limit)
        assert!(pack.unpack_frames().is_ok());

        // With a tiny limit (128 bytes), decompression should be rejected
        let result = WalDeltaPack::unpack_frames_with_limit(&pack, 128);
        assert!(result.is_err());
        match result.unwrap_err() {
            WalReplicationError::DecompressionFailed(msg) => {
                assert!(
                    msg.contains("exceeds"),
                    "Expected size limit error, got: {}",
                    msg
                );
            }
            other => panic!("Expected DecompressionFailed, got: {:?}", other),
        }
    }

    #[test]
    fn test_prepare_delta_does_not_advance_offset_until_ack_delta() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("ack_test.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE t (x TEXT);
             INSERT INTO t VALUES ('row1');",
        )
        .expect("seed wal");

        let mut streamer = WalReplicationStreamer::new(&db_path);
        let (pack1, ack1) = streamer
            .prepare_delta()
            .expect("prepare_delta 1")
            .expect("expected initial delta");
        assert_eq!(
            streamer.status().unwrap().lag.last_replicated_frame,
            0,
            "prepare_delta must NOT advance offset before ack_delta"
        );

        // Calling prepare_delta again before ack yields the exact same frame range.
        let (pack2, ack2) = streamer
            .prepare_delta()
            .expect("prepare_delta 2")
            .expect("expected unacked delta to remain available");
        assert_eq!(pack1.start_frame, pack2.start_frame);
        assert_eq!(pack1.end_frame, pack2.end_frame);
        assert_eq!(ack1.end_frame, ack2.end_frame);

        // After ack_delta, offset advances and no pending delta remains.
        streamer.ack_delta(ack2);
        assert_eq!(
            streamer.status().unwrap().lag.last_replicated_frame,
            pack1.end_frame
        );
        assert!(
            streamer
                .prepare_delta()
                .expect("prepare after ack")
                .is_none(),
            "no new frames after ack_delta"
        );
    }
}
