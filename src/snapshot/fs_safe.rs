//! Handle-relative filesystem confinement and atomic publication for `.egm` snapshots.
//!
//! Enforces one canonical path interpretation shared across validation, active
//! SQLite artifact checks, and descriptor-relative operations (eliminating CWD
//! vs `ENGRAM_SNAPSHOTS_DIR` divergence), stages output inside an exclusive
//! private `0o700` directory while keeping the staging descriptor open through
//! `renameat`, and validates opened descriptors via `fstat` without `unsafe`.
//!
//! Trust boundary note (consistent with `portability/markdown` and
//! `storage/active_artifacts`): on Linux/macOS this prevents symlink escapes,
//! special-file blocking, and cross-user staging replacement. Same-user
//! concurrent mutation of an unconfined shared directory (such as `/tmp`) is
//! outside a process-local boundary; operators should confine snapshots to an
//! owner-only `0o700` directory via `ENGRAM_SNAPSHOTS_DIR`.

use std::fs::File;
use std::path::{Component, Path, PathBuf};

use crate::error::{EngramError, Result};
use crate::storage::active_artifacts::GuardedFile;
use crate::storage::Storage;

/// Read `ENGRAM_SNAPSHOTS_DIR` when configured and non-empty.
///
/// Uses `std::env::var_os` without trimming so legitimate directory names with
/// leading/trailing whitespace and non-Unicode OS paths are preserved verbatim,
/// and a non-empty whitespace-only value fails closed during canonicalization
/// instead of silently disabling confinement.
pub(crate) fn configured_snapshots_base_dir() -> Option<PathBuf> {
    std::env::var_os("ENGRAM_SNAPSHOTS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Unambiguous resolved snapshot location shared by validation, active-SQLite
/// checks, and handle-relative open/write operations.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedSnapshotLocation {
    /// Canonical effective path used for validation messages and active-SQLite checks.
    pub(crate) effective_path: PathBuf,
    /// When confined by `ENGRAM_SNAPSHOTS_DIR`: `(canonical_base, relative_components)`.
    pub(crate) confined: Option<(PathBuf, PathBuf)>,
}

fn check_path_syntax(path: &Path) -> Result<()> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(EngramError::InvalidInput(
            "path must not be empty".to_string(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if raw.as_bytes().contains(&0) {
            return Err(EngramError::InvalidInput(
                "path must not contain null bytes".to_string(),
            ));
        }
    }
    #[cfg(not(unix))]
    {
        if raw.to_string_lossy().contains('\0') {
            return Err(EngramError::InvalidInput(
                "path must not contain null bytes".to_string(),
            ));
        }
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(EngramError::InvalidInput(format!(
                "path '{}' is outside the allowed snapshots directory",
                path.display()
            )));
        }
    }
    // Reject explicit raw `/dev` or `/proc` prefixes syntactically (without
    // CWD-dependent canonicalization); filesystem-dependent descriptor-alias
    // checks run after base-relative resolution on `effective_path`.
    if path.starts_with("/dev") || path.starts_with("/proc") {
        return Err(EngramError::InvalidInput(format!(
            "refusing to use '{}': paths under /dev and /proc are disallowed",
            path.display()
        )));
    }
    Ok(())
}

/// Reject confined snapshot operations on targets without descriptor-relative
/// `openat`/`O_NOFOLLOW` support.
#[allow(dead_code)]
pub(crate) fn reject_confined_without_descriptor_support(base_dir: Option<&Path>) -> Result<()> {
    if base_dir.is_some() {
        return Err(EngramError::InvalidInput(
            "confined snapshot operations (ENGRAM_SNAPSHOTS_DIR) require Linux/macOS descriptor-relative openat/O_NOFOLLOW support".to_string(),
        ));
    }
    Ok(())
}

/// Resolve a caller-supplied snapshot path into one unambiguous location.
///
/// - When `base_dir` (`ENGRAM_SNAPSHOTS_DIR`) is `Some(base)`:
///   - Relative paths are interpreted strictly beneath `base` (never against CWD).
///   - Absolute paths must reside under `base` (or its canonical path).
/// - When `base_dir` is `None`:
///   - Relative paths resolve against CWD and parent directories are canonicalized.
///
/// Never follows a symlink on the final path component.
pub(crate) fn resolve_snapshot_location(
    path: &Path,
    base_dir: Option<&Path>,
) -> Result<ResolvedSnapshotLocation> {
    check_path_syntax(path)?;

    if let Some(base) = base_dir {
        let canon_base = std::fs::canonicalize(base).map_err(|e| {
            EngramError::InvalidInput(format!("ENGRAM_SNAPSHOTS_DIR cannot be resolved: {e}"))
        })?;
        let rel_raw = if path.is_relative() {
            path.to_path_buf()
        } else if let Ok(stripped) = path.strip_prefix(base) {
            stripped.to_path_buf()
        } else if let Ok(stripped) = path.strip_prefix(&canon_base) {
            stripped.to_path_buf()
        } else {
            return Err(EngramError::InvalidInput(format!(
                "path '{}' is outside the allowed snapshots directory",
                path.display()
            )));
        };

        let mut clean_rel = PathBuf::new();
        for comp in rel_raw.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(name) => clean_rel.push(name),
                _ => {
                    return Err(EngramError::InvalidInput(format!(
                        "path '{}' is outside the allowed snapshots directory",
                        path.display()
                    )));
                }
            }
        }
        if clean_rel.file_name().is_none() {
            return Err(EngramError::InvalidInput(
                "path has no file name".to_string(),
            ));
        }
        let effective_path = canon_base.join(&clean_rel);
        if crate::storage::active_artifacts::is_descriptor_alias_path(&effective_path) {
            return Err(EngramError::InvalidInput(format!(
                "refusing to use '{}': paths under /dev and /proc are disallowed",
                effective_path.display()
            )));
        }
        Ok(ResolvedSnapshotLocation {
            effective_path,
            confined: Some((canon_base, clean_rel)),
        })
    } else {
        let file_name = path
            .file_name()
            .ok_or_else(|| EngramError::InvalidInput("path has no file name".to_string()))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
            EngramError::InvalidInput(format!("cannot resolve parent directory: {e}"))
        })?;
        let effective_path = canon_parent.join(file_name);
        if crate::storage::active_artifacts::is_descriptor_alias_path(&effective_path) {
            return Err(EngramError::InvalidInput(format!(
                "refusing to use '{}': paths under /dev and /proc are disallowed",
                effective_path.display()
            )));
        }
        Ok(ResolvedSnapshotLocation {
            effective_path,
            confined: None,
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_safe {
    use super::*;
    use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};
    use std::ffi::{CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    fn c_component(name: &OsStr) -> Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| {
            EngramError::InvalidInput("snapshot path component contains null byte".to_string())
        })
    }

    fn collect_protected_inodes(storage: Option<&Storage>) -> Vec<(u64, u64)> {
        crate::storage::active_artifacts::collect_active_protected_inodes(storage)
    }

    /// Open an absolute canonical directory path component-by-component with
    /// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
    fn open_dir_nofollow(canon_abs: &Path) -> Result<File> {
        let root_fd = rfs::openat(
            rfs::CWD,
            c"/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        let mut dir = File::from(root_fd);
        for component in canon_abs.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let cname = c_component(name)?;
                    let next_fd = rfs::openat(
                        &dir,
                        &cname,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|e| {
                        let io_err = std::io::Error::from(e);
                        EngramError::InvalidInput(format!(
                            "cannot safely traverse directory component '{}': {io_err}",
                            name.to_string_lossy()
                        ))
                    })?;
                    dir = File::from(next_fd);
                }
                _ => {
                    return Err(EngramError::InvalidInput(
                        "snapshot directory contains non-normal path component".to_string(),
                    ));
                }
            }
        }
        Ok(dir)
    }

    /// Resolve `(pinned_parent_dir_fd, final_file_cname)` strictly from a
    /// pre-resolved [`ResolvedSnapshotLocation`], never following any symlink
    /// beneath `ENGRAM_SNAPSHOTS_DIR` or on the final component.
    fn pin_parent_dir(loc: &ResolvedSnapshotLocation) -> Result<(File, CString)> {
        if let Some((canon_base, clean_rel)) = &loc.confined {
            let mut comps = Vec::new();
            for comp in clean_rel.components() {
                let Component::Normal(name) = comp else {
                    return Err(EngramError::InvalidInput(format!(
                        "path '{}' is outside the allowed snapshots directory",
                        loc.effective_path.display()
                    )));
                };
                comps.push(name);
            }
            let Some((file_name, parent_comps)) = comps.split_last() else {
                return Err(EngramError::InvalidInput(
                    "path has no file name".to_string(),
                ));
            };
            let mut dir = open_dir_nofollow(canon_base)?;
            for comp in parent_comps {
                let cname = c_component(comp)?;
                let next_fd = rfs::openat(
                    &dir,
                    &cname,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| {
                    let io_err = std::io::Error::from(e);
                    EngramError::InvalidInput(format!(
                        "snapshot path '{}' cannot traverse confined subdirectory '{}': {io_err}",
                        loc.effective_path.display(),
                        comp.to_string_lossy()
                    ))
                })?;
                dir = File::from(next_fd);
            }
            Ok((dir, c_component(file_name)?))
        } else {
            let file_name = loc
                .effective_path
                .file_name()
                .ok_or_else(|| EngramError::InvalidInput("path has no file name".to_string()))?;
            let canon_parent = loc.effective_path.parent().ok_or_else(|| {
                EngramError::InvalidInput("path has no parent directory".to_string())
            })?;
            let dir = open_dir_nofollow(canon_parent)?;
            Ok((dir, c_component(file_name)?))
        }
    }

    #[allow(clippy::unnecessary_cast)]
    fn verify_write_target_safe(
        parent_fd: &File,
        cname: &CString,
        protected: &[(u64, u64)],
    ) -> Result<()> {
        match rfs::statat(parent_fd, cname, AtFlags::SYMLINK_NOFOLLOW) {
            Err(err) if err == rustix::io::Errno::NOENT => Ok(()),
            Err(err) => Err(EngramError::Io(std::io::Error::from(err))),
            Ok(st) => {
                if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                    return Err(EngramError::InvalidInput(
                        "snapshot output path must be a regular file (symlinks and special files are disallowed)".to_string(),
                    ));
                }
                if st.st_nlink > 1 {
                    return Err(EngramError::InvalidInput(
                        "snapshot output path must not have multiple hard links".to_string(),
                    ));
                }
                if protected.contains(&(st.st_dev as u64, st.st_ino as u64)) {
                    return Err(EngramError::InvalidInput(
                        "refusing to write snapshot over active Engram SQLite artifact".to_string(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// RAII cleanup guard for the private `0o700` staging directory so both
    /// ordinary error returns AND panic unwinds inside `write_fn` remove the
    /// unpublished payload and staging directory while logging failures.
    struct StagingCleanupGuard<'a> {
        parent_fd: &'a File,
        stage_dir_name: &'a CString,
        stage_fd: Option<File>,
        payload_name: &'a std::ffi::CStr,
        published: bool,
    }

    impl Drop for StagingCleanupGuard<'_> {
        fn drop(&mut self) {
            if let Some(stage_fd) = self.stage_fd.take() {
                if !self.published {
                    if let Err(err) = rfs::unlinkat(&stage_fd, self.payload_name, AtFlags::empty())
                    {
                        if err != rustix::io::Errno::NOENT {
                            tracing::warn!(
                                error = %std::io::Error::from(err),
                                "Failed to remove unpublished snapshot staging payload"
                            );
                        }
                    }
                }
                drop(stage_fd);
            }
            if let Err(err) = rfs::unlinkat(self.parent_fd, self.stage_dir_name, AtFlags::REMOVEDIR)
            {
                if err != rustix::io::Errno::NOENT {
                    tracing::warn!(
                        error = %std::io::Error::from(err),
                        "Failed to remove snapshot staging directory"
                    );
                }
            }
        }
    }

    #[allow(clippy::unnecessary_cast)]
    pub(crate) fn open_snapshot_for_read(
        storage: Option<&Storage>,
        path: &Path,
        base_dir: Option<&Path>,
    ) -> Result<GuardedFile> {
        let loc = resolve_snapshot_location(path, base_dir)?;
        let raw_guard =
            crate::storage::active_artifacts::acquire_raw_path_guard(&loc.effective_path)?;
        if let Some(s) = storage {
            s.refuse_active_sqlite_artifact(&loc.effective_path)?;
        }
        let protected = collect_protected_inodes(storage);
        let (parent_fd, cname) = pin_parent_dir(&loc)?;

        // Inspect entry via statat(SYMLINK_NOFOLLOW) BEFORE opening to prevent
        // transiently opening an active SQLite lock-bearing inode (including
        // hard links) or blocking on a FIFO.
        let st = rfs::statat(&parent_fd, &cname, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(std::io::Error::from)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(EngramError::InvalidInput(
                "snapshot input must be a regular file (symlinks and special files are disallowed)"
                    .to_string(),
            ));
        }
        if st.st_nlink > 1 {
            return Err(EngramError::InvalidInput(
                "snapshot input must not have multiple hard links".to_string(),
            ));
        }
        if protected.contains(&(st.st_dev as u64, st.st_ino as u64)) {
            return Err(EngramError::InvalidInput(
                "refusing to open active Engram SQLite artifact as a snapshot".to_string(),
            ));
        }

        let owned_fd = rfs::openat(
            &parent_fd,
            &cname,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        let file = File::from(owned_fd);
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.dev() != st.st_dev as u64
            || meta.ino() != st.st_ino as u64
            || protected.contains(&(meta.dev(), meta.ino()))
        {
            return Err(EngramError::InvalidInput(
                "snapshot input changed or is not a safe regular file".to_string(),
            ));
        }
        Ok(GuardedFile::new(file, raw_guard))
    }

    pub(crate) fn write_snapshot_atomically<T>(
        storage: Option<&Storage>,
        path: &Path,
        base_dir: Option<&Path>,
        write_fn: impl FnOnce(&mut File) -> Result<T>,
    ) -> Result<T> {
        let loc = resolve_snapshot_location(path, base_dir)?;
        let _raw_guard =
            crate::storage::active_artifacts::acquire_raw_path_guard(&loc.effective_path)?;
        if let Some(s) = storage {
            s.refuse_active_sqlite_artifact(&loc.effective_path)?;
        }
        let protected = collect_protected_inodes(storage);
        let (parent_fd, cname) = pin_parent_dir(&loc)?;
        verify_write_target_safe(&parent_fd, &cname, &protected)?;

        let parent_meta = parent_fd.metadata()?;

        // Stage inside an exclusive private 0o700 directory anchored on the same
        // filesystem (`parent_fd`) so no other OS principal can replace or inspect
        // the staging entry before atomic publication.
        let stage_dir_name =
            CString::new(format!(".engram-snap-stage-{}", uuid::Uuid::new_v4()))
                .map_err(|_| EngramError::Internal("invalid stage dir name".to_string()))?;
        rfs::mkdirat(&parent_fd, &stage_dir_name, Mode::RWXU).map_err(std::io::Error::from)?;

        let payload_name = c"payload.egm";
        let mut cleanup = StagingCleanupGuard {
            parent_fd: &parent_fd,
            stage_dir_name: &stage_dir_name,
            stage_fd: None,
            payload_name,
            published: false,
        };

        let stage_fd = File::from(
            rfs::openat(
                &parent_fd,
                &stage_dir_name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?,
        );
        let stage_meta = stage_fd.metadata()?;
        if !stage_meta.is_dir()
            || (stage_meta.mode() & 0o077) != 0
            || stage_meta.dev() != parent_meta.dev()
        {
            drop(stage_fd);
            return Err(EngramError::InvalidInput(
                "private snapshot staging directory failed permission/device verification"
                    .to_string(),
            ));
        }
        cleanup.stage_fd = Some(stage_fd);

        let tmp_fd = {
            let sfd = cleanup
                .stage_fd
                .as_ref()
                .ok_or_else(|| EngramError::Internal("missing stage_fd".to_string()))?;
            rfs::openat(
                sfd,
                payload_name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(std::io::Error::from)?
        };
        let mut tmp_file = File::from(tmp_fd);

        let tmp_meta = tmp_file.metadata()?;
        // A freshly created O_CREAT|O_EXCL file is always owned by our effective UID;
        // matching `stage_meta.uid() == tmp_meta.uid()` verifies ownership of the
        // private 0o700 staging directory without requiring `unsafe`.
        if !tmp_meta.is_file()
            || tmp_meta.uid() != stage_meta.uid()
            || (tmp_meta.mode() & 0o077) != 0
            || tmp_meta.nlink() != 1
            || tmp_meta.dev() != stage_meta.dev()
        {
            return Err(EngramError::InvalidInput(
                "snapshot staging file failed ownership/permission verification".to_string(),
            ));
        }
        let tmp_identity = (tmp_meta.dev(), tmp_meta.ino());

        let val = write_fn(&mut tmp_file)?;
        rfs::fsync(&tmp_file).map_err(std::io::Error::from)?;

        let sfd = cleanup
            .stage_fd
            .as_ref()
            .ok_or_else(|| EngramError::Internal("missing stage_fd".to_string()))?;

        // Verify staging entry identity still matches our open `tmp_file` descriptor
        // right before atomic `renameat` (catches even same-user staging replacement).
        #[allow(clippy::unnecessary_cast)]
        {
            let cur_stage = rfs::statat(sfd, payload_name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(std::io::Error::from)?;
            if FileType::from_raw_mode(cur_stage.st_mode) != FileType::RegularFile
                || (cur_stage.st_dev as u64, cur_stage.st_ino as u64) != tmp_identity
                || cur_stage.st_nlink != 1
            {
                return Err(EngramError::InvalidInput(
                    "snapshot staging entry was replaced before publication".to_string(),
                ));
            }
        }

        // Keep `tmp_file` open and owned throughout destination verification and
        // atomic cross-directory `renameat` from the private 0o700 staging dir.
        verify_write_target_safe(&parent_fd, &cname, &protected)?;
        crate::storage::active_artifacts::refuse_any_active_sqlite_artifact(&loc.effective_path)?;
        if let Some(s) = storage {
            s.refuse_active_sqlite_artifact(&loc.effective_path)?;
        }
        rfs::renameat(sfd, payload_name, &parent_fd, &cname).map_err(std::io::Error::from)?;
        cleanup.published = true;
        drop(tmp_file);
        rfs::fsync(&parent_fd).map_err(std::io::Error::from)?;
        drop(cleanup);
        Ok(val)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod fallback_safe {
    use super::*;
    use std::fs::OpenOptions;

    struct FallbackTempCleanup {
        path: PathBuf,
        published: bool,
    }

    impl Drop for FallbackTempCleanup {
        fn drop(&mut self) {
            if !self.published {
                if let Err(err) = std::fs::remove_file(&self.path) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(
                            error = %err,
                            "Failed to remove temporary snapshot staging file"
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn open_snapshot_for_read(
        storage: Option<&Storage>,
        path: &Path,
        base_dir: Option<&Path>,
    ) -> Result<GuardedFile> {
        reject_confined_without_descriptor_support(base_dir)?;
        let loc = resolve_snapshot_location(path, None)?;
        let raw_guard =
            crate::storage::active_artifacts::acquire_raw_path_guard(&loc.effective_path)?;
        if let Some(s) = storage {
            s.refuse_active_sqlite_artifact(&loc.effective_path)?;
        }
        let meta = std::fs::symlink_metadata(&loc.effective_path)?;
        if !meta.file_type().is_file() {
            return Err(EngramError::InvalidInput(
                "snapshot input must be a regular file".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let protected =
                crate::storage::active_artifacts::collect_active_protected_inodes(storage);
            if meta.nlink() != 1 {
                return Err(EngramError::InvalidInput(
                    "snapshot input must not have multiple hard links".to_string(),
                ));
            }
            if protected.contains(&(meta.dev(), meta.ino())) {
                return Err(EngramError::InvalidInput(
                    "refusing to open active Engram SQLite artifact as a snapshot".to_string(),
                ));
            }
        }
        let file = File::open(&loc.effective_path)?;
        let opened = file.metadata()?;
        if !opened.is_file() {
            return Err(EngramError::InvalidInput(
                "snapshot input must be a regular file".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let protected =
                crate::storage::active_artifacts::collect_active_protected_inodes(storage);
            if opened.nlink() != 1
                || opened.dev() != meta.dev()
                || opened.ino() != meta.ino()
                || protected.contains(&(opened.dev(), opened.ino()))
            {
                return Err(EngramError::InvalidInput(
                    "snapshot input changed or is not a safe regular file".to_string(),
                ));
            }
        }
        Ok(GuardedFile::new(file, raw_guard))
    }

    pub(crate) fn write_snapshot_atomically<T>(
        storage: Option<&Storage>,
        path: &Path,
        base_dir: Option<&Path>,
        write_fn: impl FnOnce(&mut File) -> Result<T>,
    ) -> Result<T> {
        reject_confined_without_descriptor_support(base_dir)?;
        let loc = resolve_snapshot_location(path, None)?;
        let _raw_guard =
            crate::storage::active_artifacts::acquire_raw_path_guard(&loc.effective_path)?;
        if let Some(s) = storage {
            s.refuse_active_sqlite_artifact(&loc.effective_path)?;
        }
        match std::fs::symlink_metadata(&loc.effective_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(EngramError::Io(e)),
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(EngramError::InvalidInput(
                        "snapshot output path must be a regular file".to_string(),
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let protected =
                        crate::storage::active_artifacts::collect_active_protected_inodes(storage);
                    if meta.nlink() > 1 {
                        return Err(EngramError::InvalidInput(
                            "snapshot output path must not have multiple hard links".to_string(),
                        ));
                    }
                    if protected.contains(&(meta.dev(), meta.ino())) {
                        return Err(EngramError::InvalidInput(
                            "refusing to write snapshot over active Engram SQLite artifact"
                                .to_string(),
                        ));
                    }
                }
            }
        }
        let parent = loc
            .effective_path
            .parent()
            .ok_or_else(|| EngramError::InvalidInput("snapshot path has no parent".to_string()))?;
        let tmp_path = parent.join(format!(".engram-snap-{}.tmp", uuid::Uuid::new_v4()));
        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        let mut cleanup = FallbackTempCleanup {
            path: tmp_path.clone(),
            published: false,
        };
        let val = write_fn(&mut tmp_file)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        std::fs::rename(&tmp_path, &loc.effective_path)?;
        cleanup.published = true;
        Ok(val)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use unix_safe::{open_snapshot_for_read, write_snapshot_atomically};

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) use fallback_safe::{open_snapshot_for_read, write_snapshot_atomically};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn resolve_snapshot_location_interprets_relative_path_under_base_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("snaps");
        std::fs::create_dir_all(base.join("sub")).unwrap();
        let canon_base = std::fs::canonicalize(&base).unwrap();

        let loc = resolve_snapshot_location(Path::new("sub/x.egm"), Some(&base))
            .expect("relative confined path");
        assert_eq!(loc.effective_path, canon_base.join("sub").join("x.egm"));
        assert_eq!(
            loc.confined,
            Some((canon_base.clone(), PathBuf::from("sub/x.egm")))
        );

        let abs_loc = resolve_snapshot_location(&base.join("sub/x.egm"), Some(&base))
            .expect("absolute confined path");
        assert_eq!(abs_loc.effective_path, loc.effective_path);
        assert_eq!(abs_loc.confined, loc.confined);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn write_snapshot_atomically_stages_privately_and_aborts_on_staging_swap() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("published.egm");
        std::fs::write(&target, b"original-good-snapshot").unwrap();

        // Simulate concurrent replacement of `payload.egm` inside the private 0o700
        // staging directory before publication completes.
        let parent_copy = dir.path().to_path_buf();
        let err = write_snapshot_atomically(None, &target, Some(dir.path()), move |tmp| {
            tmp.write_all(b"new-honest-snapshot")?;
            let stage_dir = std::fs::read_dir(&parent_copy)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".engram-snap-stage-"))
                })
                .expect("private staging directory must exist during write");
            let stage_mode = std::fs::metadata(&stage_dir)?.permissions().mode() & 0o777;
            assert_eq!(stage_mode, 0o700, "staging dir must be private 0o700");

            let payload = stage_dir.join("payload.egm");
            let payload_mode = std::fs::metadata(&payload)?.permissions().mode() & 0o777;
            assert_eq!(payload_mode, 0o600, "staging payload must be private 0o600");

            // Swap staging entry with an attacker-controlled file.
            std::fs::remove_file(&payload)?;
            std::fs::write(&payload, b"attacker-substituted-bytes")?;
            Ok(())
        })
        .expect_err("staging-entry replacement must abort publication");
        assert!(
            err.to_string().contains("replaced before publication"),
            "unexpected error: {err}"
        );
        // Original destination must remain untouched and staging dir cleaned up.
        assert_eq!(std::fs::read(&target).unwrap(), b"original-good-snapshot");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".engram-snap-stage-")
            })
            .collect();
        assert!(leftovers.is_empty(), "staging dir must be cleaned up");

        // Normal publication succeeds atomically and leaves no staging leftovers.
        write_snapshot_atomically(None, &target, Some(dir.path()), |tmp| {
            tmp.write_all(b"clean-published-bytes")?;
            Ok(())
        })
        .expect("normal atomic publication must succeed");
        assert_eq!(std::fs::read(&target).unwrap(), b"clean-published-bytes");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn open_snapshot_for_read_rejects_hardlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let regular = dir.path().join("snap.egm");
        std::fs::write(&regular, b"payload").unwrap();
        let hard = dir.path().join("snap_hard.egm");
        std::fs::hard_link(&regular, &hard).unwrap();

        let err = open_snapshot_for_read(None, &hard, Some(dir.path()))
            .expect_err("read-side open must reject hardlinked snapshot");
        assert!(
            err.to_string().contains("hard links"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn fallback_guard_rejects_confined_base_dir_without_descriptor_support() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(reject_confined_without_descriptor_support(None).is_ok());
        let err = reject_confined_without_descriptor_support(Some(dir.path()))
            .expect_err("confined operations must fail closed on non-Linux/macOS fallback");
        assert!(
            err.to_string().contains("Linux/macOS"),
            "unexpected error: {err}"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn write_snapshot_atomically_cleans_up_staging_dir_on_closure_panic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("panic_target.egm");
        std::fs::write(&target, b"preserved").unwrap();

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<()> = write_snapshot_atomically(None, &target, Some(dir.path()), |tmp| {
                tmp.write_all(b"partial-uncommitted")?;
                panic!("simulated write_fn panic during staging");
            });
        }));
        assert!(panicked.is_err(), "closure panic must unwind");
        assert_eq!(std::fs::read(&target).unwrap(), b"preserved");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".engram-snap-stage-")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "RAII StagingCleanupGuard must remove staging dir on panic unwind"
        );
    }
}
