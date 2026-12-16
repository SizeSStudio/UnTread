//! Reading the hub's own files (`secrets.env`, `config/*.yaml`) without a check-then-read gap: open once
//! with `O_NOFOLLOW | O_NONBLOCK`, check type, owner and mode on that fd (`fstat`), read from the same fd.
//! A symlink, FIFO or directory swapped in between cannot be read through or hang the start.

use std::io::Read;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

/// How strict the mode check is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strictness {
    /// No group/other bits at all (0600 or stricter): credentials.
    Private,
    /// Not writable by group/other: settings that decide where credentials go and who the owner is.
    NoForeignWrite,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FileError {
    #[error("{path} is not a regular file (symlinks are refused)")]
    NotAFile { path: PathBuf },
    #[error("{path} has mode {mode:o}: {want}")]
    Mode {
        path: PathBuf,
        mode: u32,
        want: &'static str,
    },
    #[error("{path} must belong to the user running ut-hub (uid {expected}, file uid {actual})")]
    Owner {
        path: PathBuf,
        expected: u32,
        actual: u32,
    },
    #[error("{path} is larger than {max} bytes")]
    TooLarge { path: PathBuf, max: u64 },
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// The file's bytes (wiped on drop), or `None` when it does not exist.
pub(crate) fn read_checked(
    path: &Path,
    max: u64,
    strict: Strictness,
) -> Result<Option<Zeroizing<Vec<u8>>>, FileError> {
    let io = |source: std::io::Error| FileError::Io {
        path: path.to_owned(),
        source,
    };
    let Some(file) = open(path)? else {
        return Ok(None);
    };
    check(path, &file, strict)?;
    let mut buf = Zeroizing::new(Vec::new());
    file.take(max + 1).read_to_end(&mut buf).map_err(io)?;
    if buf.len() as u64 > max {
        return Err(FileError::TooLarge {
            path: path.to_owned(),
            max,
        });
    }
    Ok(Some(buf))
}

/// Result of [`read_regular_bounded`].
pub(crate) struct BoundedFile {
    pub bytes: Vec<u8>,
    pub mtime_ms: Option<i64>,
}

/// Reads any regular file (without requiring `0600` mode) without a check-then-read gap: opens
/// once with `O_NOFOLLOW | O_NONBLOCK`, verifies regular file on the opened fd (`fstat`), reads at
/// most `max` bytes, and returns bytes + `mtime_ms` (or `None` when not found).
pub(crate) fn read_regular_bounded(
    path: &Path,
    max: u64,
) -> Result<Option<BoundedFile>, FileError> {
    let io = |source: std::io::Error| FileError::Io {
        path: path.to_owned(),
        source,
    };
    let Some(file) = open(path)? else {
        return Ok(None);
    };
    let meta = file.metadata().map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        let ft = meta.file_type();
        if !ft.is_file() || ft.is_fifo() || ft.is_socket() {
            return Err(FileError::NotAFile {
                path: path.to_owned(),
            });
        }
    }
    #[cfg(not(unix))]
    if !meta.file_type().is_file() {
        return Err(FileError::NotAFile {
            path: path.to_owned(),
        });
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 > max {
        return Err(FileError::TooLarge {
            path: path.to_owned(),
            max,
        });
    }
    Ok(Some(BoundedFile { bytes, mtime_ms }))
}

#[cfg(unix)]
fn open(path: &Path) -> Result<Option<std::fs::File>, FileError> {
    use rustix::fs::{Mode, OFlags};
    match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(std::fs::File::from(fd))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        // `O_NOFOLLOW` on a symlink.
        Err(rustix::io::Errno::LOOP) => Err(FileError::NotAFile {
            path: path.to_owned(),
        }),
        Err(e) => Err(FileError::Io {
            path: path.to_owned(),
            source: e.into(),
        }),
    }
}

#[cfg(not(unix))]
fn open(path: &Path) -> Result<Option<std::fs::File>, FileError> {
    match std::fs::File::open(path) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(FileError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

#[cfg(unix)]
fn check(path: &Path, file: &std::fs::File, strict: Strictness) -> Result<(), FileError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    // `File::metadata` is `fstat` on this fd: the object we will read, not whatever the path names now.
    let meta = file.metadata().map_err(|source| FileError::Io {
        path: path.to_owned(),
        source,
    })?;
    let ft = meta.file_type();
    if !ft.is_file() || ft.is_fifo() || ft.is_socket() {
        return Err(FileError::NotAFile {
            path: path.to_owned(),
        });
    }
    let mode = meta.mode() & 0o7777;
    let (bad, want) = match strict {
        Strictness::Private => (0o077, "must be 0600 or stricter: chmod 600 it"),
        Strictness::NoForeignWrite => (0o022, "must not be group/other writable: chmod go-w it"),
    };
    if mode & bad != 0 {
        return Err(FileError::Mode {
            path: path.to_owned(),
            mode,
            want,
        });
    }
    let expected = rustix::process::geteuid().as_raw();
    if meta.uid() != expected {
        return Err(FileError::Owner {
            path: path.to_owned(),
            expected,
            actual: meta.uid(),
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check(path: &Path, file: &std::fs::File, _strict: Strictness) -> Result<(), FileError> {
    // No POSIX modes: the account's profile ACLs are the protection there.
    let meta = file.metadata().map_err(|source| FileError::Io {
        path: path.to_owned(),
        source,
    })?;
    if !meta.file_type().is_file() {
        return Err(FileError::NotAFile {
            path: path.to_owned(),
        });
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn fifo_is_refused_without_hanging() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("f");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&p)
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            read_checked(&p, 10, Strictness::Private),
            Err(FileError::NotAFile { .. })
        ));
    }

    #[test]
    fn size_is_checked_on_what_was_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, "0123456789A").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            read_checked(&p, 10, Strictness::Private),
            Err(FileError::TooLarge { .. })
        ));
        assert_eq!(
            read_checked(&p, 11, Strictness::Private)
                .unwrap()
                .unwrap()
                .len(),
            11
        );
    }

    #[test]
    fn no_foreign_write_allows_0644_not_0664() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, "x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_checked(&p, 10, Strictness::NoForeignWrite).is_ok());
        assert!(read_checked(&p, 10, Strictness::Private).is_err());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert!(matches!(
            read_checked(&p, 10, Strictness::NoForeignWrite),
            Err(FileError::Mode { .. })
        ));
    }
}
