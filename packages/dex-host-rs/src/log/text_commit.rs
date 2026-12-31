//! A burst can leave several complete rows on disk before the cursor is
//! published. Stage its new cursor first. Renaming that very file publishes
//! the whole group and removes the recovery marker in one operation.

use super::{Event, Meta, Row, lease, log_path};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

fn pending(dir: &Path) -> PathBuf {
    dir.join("meta.text.pending")
}

fn sync_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(super) fn stage(dir: &Path, next: Meta) -> io::Result<()> {
    let tmp = lease::meta_path(dir).with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&serde_json::to_vec(&next).map_err(io::Error::other)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, pending(dir))?;
    sync_directory(dir)
}

pub(super) fn publish(dir: &Path, next: Meta, file: &mut File, bytes: &[u8]) -> io::Result<()> {
    stage(dir, next)?;
    file.write_all(bytes)?;
    file.sync_data()?;
    fs::rename(pending(dir), lease::meta_path(dir))?;
    // The rename is the commit point. Readers can now observe the cursor,
    // so reporting a refused append here could duplicate published text.
    if let Err(error) = sync_directory(dir) {
        eprintln!("text commit published but directory sync failed: {error}");
    }
    Ok(())
}

/// Under a shared lock, readers must not replay a failed publication.
pub(super) fn visible_rows(dir: &Path) -> io::Result<usize> {
    if !pending(dir).try_exists()? {
        return Ok(usize::MAX);
    }
    usize::try_from(lease::read_meta(dir)?.last_cursor).map_err(io::Error::other)
}

/// Called under the exclusive lease lock before the next write or acquisition.
/// Only an interrupted burst needs a scan. Refuse to trim a mismatched log.
pub(super) fn recover(dir: &Path, committed: Meta) -> io::Result<()> {
    let marker = pending(dir);
    if !marker.try_exists()? {
        return Ok(());
    }
    let next: Meta = serde_json::from_slice(&fs::read(&marker)?).map_err(io::Error::other)?;
    if next.generation != committed.generation || next.last_cursor <= committed.last_cursor {
        return Err(io::Error::other("stale pending text commit"));
    }
    let path = log_path(dir);
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::other("expected a regular log for text recovery"));
    }
    let file = File::options().read(true).write(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() != 1 {
            return Err(io::Error::other("refusing to trim a shared log"));
        }
    }
    let mut reader = BufReader::new(&file);
    let mut cursor = 0;
    let mut keep = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if len == 0 || !line.ends_with(b"\n") {
            break;
        }
        let row: Row = serde_json::from_slice(&line).map_err(io::Error::other)?;
        cursor += 1;
        if row.cursor.0 != cursor || cursor > next.last_cursor {
            return Err(io::Error::other("inconsistent pending text cursor"));
        }
        if cursor <= committed.last_cursor {
            keep += len as u64;
        } else if !matches!(row.event, Event::TextDelta { .. }) {
            return Err(io::Error::other("non-text row after committed cursor"));
        }
    }
    if cursor < committed.last_cursor {
        return Err(io::Error::other("missing committed log rows"));
    }
    file.set_len(keep)?;
    file.sync_all()?;
    fs::remove_file(marker)?;
    sync_directory(dir)
}
