//! Keep the last valid persisted configuration separate from the new write.
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

pub(super) fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// Prefer a valid primary. Missing or invalid primaries may be recovered from
/// a valid backup. If both fail, retain the original error, not empty defaults.
pub(super) fn read_with_backup<T, E>(
    path: &Path,
    read: impl Fn(&Path) -> Result<Option<T>, E>,
) -> Result<(Option<T>, bool), E> {
    match read(path) {
        Ok(Some(value)) => Ok((Some(value), false)),
        Ok(None) => read(&backup_path(path)).map(|value| {
            let recovered = value.is_some();
            (value, recovered)
        }),
        Err(primary_error) => match read(&backup_path(path)) {
            Ok(Some(value)) => Ok((Some(value), true)),
            _ => Err(primary_error),
        },
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    // Unique, same-directory temp file. Flush file contents before installing
    // the new name; never unlink the existing good file on rename failure.
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|err| err.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// Protect pre-existing settings at startup even if the user never edits them.
pub(super) fn seed_backup(path: &Path, valid: impl Fn(&[u8]) -> bool) -> io::Result<()> {
    let Some(current) = read_optional(path)?.filter(|data| valid(data)) else {
        return Ok(());
    };
    let backup = backup_path(path);
    if !read_optional(&backup)?.is_some_and(|data| valid(&data)) {
        atomic_write(&backup, &current)?;
    }
    Ok(())
}

/// First make a durable backup of the previous valid primary (or seed a
/// backup on the first save), then install the replacement. A corrupt primary
/// must never displace a valid backup. Refuse to overwrite unrecoverable files.
pub(super) fn write_with_backup(
    path: &Path,
    bytes: &[u8],
    valid: impl Fn(&[u8]) -> bool,
) -> io::Result<()> {
    if !valid(bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid replacement configuration",
        ));
    }
    let backup = backup_path(path);
    let current = read_optional(path)?;
    if let Some(previous) = current.as_deref().filter(|data| valid(data)) {
        atomic_write(&backup, previous)?;
    } else {
        match read_optional(&backup)? {
            Some(previous) if valid(&previous) => {}
            None if current.is_none() => atomic_write(&backup, bytes)?,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("No valid configuration to preserve at {}", path.display()),
                ));
            }
        }
    }
    atomic_write(path, bytes)
}
