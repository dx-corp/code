//! Where a run keeps its working files: the turn's log, which holds what the
//! run read, and Git's own folder.
//!
//! Each run has a folder beside the ledger that only the person's own account
//! can open. It goes when the run ends. One left by a crash goes when the
//! ledger is next written after the run's lease has ended.

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct Work(PathBuf);

impl Work {
    /// A fresh private folder for one attempt at `run_id`.
    pub(crate) fn create(all: &Path, run_id: &str) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(all) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = all.join(format!("{run_id}.{}-{next}", std::process::id()));
        builder.create(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn folder(ledger: &Path) -> PathBuf {
    ledger.with_extension("working")
}

/// Remove what runs that are no longer going left behind. Call with the ledger
/// locked.
pub(crate) fn keep_only(ledger: &Path, running: &HashSet<&str>) -> io::Result<()> {
    let entries = match fs::read_dir(folder(ledger)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let run = name.to_str().and_then(|name| name.split_once('.'));
        if run.is_some_and(|(run, _)| running.contains(run)) {
            continue;
        }
        match fs::remove_dir_all(entry.path()) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_files_go_with_the_run_and_leftovers_go_later() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("automations.json");
        let all = folder(&ledger);
        let done = Work::create(&all, "run-1").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [all.as_path(), done.path()] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        let path = done.path().to_path_buf();
        fs::write(path.join("log"), "what it read").unwrap();
        drop(done);
        assert!(!path.exists());

        // A killed process runs no drop.
        let killed = std::mem::ManuallyDrop::new(Work::create(&all, "run-2").unwrap());
        let going = Work::create(&all, "run-3").unwrap();
        keep_only(&ledger, &HashSet::from(["run-2", "run-3"])).unwrap();
        assert!(killed.path().exists());
        keep_only(&ledger, &HashSet::from(["run-3"])).unwrap();
        assert!(!killed.path().exists());
        assert!(going.path().exists());
    }
}
