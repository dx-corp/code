//! What automation runs answered, one file per run beside the ledger.
//!
//! Only the person's own account can read the files. A file goes when its
//! automation is deleted or the ledger drops its run.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

pub(crate) const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// The start of a run's answer, up to the size limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    text: String,
    full: bool,
}

impl Answer {
    pub(crate) fn push(&mut self, more: &str) {
        if self.full {
            return;
        }
        let end = more.floor_char_boundary(MAX_ANSWER_BYTES - self.text.len());
        self.text.push_str(&more[..end]);
        self.full = end < more.len();
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

fn folder(ledger: &Path) -> PathBuf {
    ledger.with_extension("answers")
}

fn file(ledger: &Path, run_id: &str) -> Option<PathBuf> {
    let plain = !run_id.is_empty()
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    plain.then(|| folder(ledger).join(format!("{run_id}.txt")))
}

/// Call with the ledger locked, so a delete cannot run in between.
pub(crate) fn save(ledger: &Path, run_id: &str, answer: &str) -> io::Result<()> {
    let path = file(ledger, run_id)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "unexpected run id"))?;
    let folder = folder(ledger);
    let mut builder = fs::DirBuilder::new();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    match builder.create(&folder) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let part = path.with_extension("part");
    remove(&part)?;
    let mut file = options.open(&part)?;
    file.write_all(answer.as_bytes())?;
    file.sync_all()?;
    fs::rename(&part, &path)
}

/// `None` when the run has no saved answer.
pub(crate) fn read(ledger: &Path, run_id: &str) -> io::Result<Option<String>> {
    let Some(path) = file(ledger, run_id) else {
        return Ok(None);
    };
    match fs::read_to_string(path) {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Remove every answer whose run is not in `kept`. Call with the ledger locked.
pub(crate) fn keep_only(ledger: &Path, kept: &HashSet<&str>) -> io::Result<()> {
    let entries = match fs::read_dir(folder(ledger)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        let saved = path.extension().is_some_and(|kind| kind == "txt");
        let run = path.file_stem().and_then(|name| name.to_str());
        if !(saved && run.is_some_and(|run| kept.contains(run))) {
            remove(&path)?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_answer_is_cut_between_characters() {
        let mut answer = Answer::default();
        answer.push(&"a".repeat(MAX_ANSWER_BYTES - 1));
        answer.push("é and more");
        answer.push("x");
        assert_eq!(answer.text().len(), MAX_ANSWER_BYTES - 1);
        assert!(answer.text().ends_with('a'));
    }

    #[test]
    fn a_run_id_cannot_name_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("automations.json");
        for id in ["", "../escape", "a/b", "."] {
            assert!(save(&ledger, id, "text").is_err());
            assert_eq!(read(&ledger, id).unwrap(), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_the_account_can_read_an_answer() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("automations.json");
        save(&ledger, "run-1", "text").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder(&ledger)), 0o700);
        assert_eq!(mode(&file(&ledger, "run-1").unwrap()), 0o600);
    }
}
