//! Private Job files created in the destination directory and atomically
//! renamed into place. Existing hard links never cause another file's contents
//! to be truncated, and final-component symlinks are never followed.
use crate::json::{self, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create(path: &Path) -> io::Result<(Temporary, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    for _ in 0..16 {
        let name = parent.join(format!(
            ".codetether-job-{}-{now}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&name)
        {
            Ok(file) => return Ok((Temporary(name), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Publish complete JSON plus newline, fsyncing data and the directory entry.
/// A destination symlink is replaced itself; its target is never opened.
pub fn write_result(path: &Path, value: &Value) -> io::Result<()> {
    let (temporary, mut file) = create(path)?;
    writeln!(file, "{}", json::encode(value))?;
    file.sync_all()?;
    fs::rename(&temporary.0, path)?;
    File::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    Ok(())
}

/// Start a fresh mode-0600 worker log. Refuse a known symlink or special-file
/// destination. Atomic replacement avoids truncating existing hard-link targets.
pub fn open_log(path: &Path) -> io::Result<File> {
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let (temporary, file) = create(path)?;
    fs::rename(&temporary.0, path)?;
    Ok(file)
}
