//! Copies of files a write replaced, kept in the app's own folder.
//!
//! Only this account can read them. They never go in the project, where Git
//! could pick up an old secret. A copy lasts 30 days, or less only when all of
//! them together pass the size limit: then the oldest go first. Copies that an
//! earlier version left in projects are never touched.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_BYTES: u64 = 500 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_hours(30 * 24);

/// Where the copies are.
fn folder() -> Option<PathBuf> {
    crate::path_utils::maestro_home_dir().map(|home| home.join("file-backups"))
}

/// Keeps `contents`, which a write to `path` is about to replace, and says
/// where the copy is.
pub(super) fn keep(path: &Path, contents: &[u8]) -> std::io::Result<PathBuf> {
    let folder = folder().ok_or_else(|| std::io::Error::other("there is no home folder"))?;
    keep_in(&folder, path, contents)
}

fn keep_in(folder: &Path, path: &Path, contents: &[u8]) -> std::io::Result<PathBuf> {
    let mut make = std::fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(folder)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let time = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%S%.3fZ");
    // Made readable by this account only. The random part keeps two apart.
    let mut copy = tempfile::Builder::new()
        .prefix(&format!("{time}-"))
        .suffix(&format!("-{}", short(&name)))
        .tempfile_in(folder)?;
    copy.write_all(contents)?;
    let (_, copy) = copy.keep()?;
    clean_up(folder, &copy, MAX_BYTES, SystemTime::now());
    Ok(copy)
}

/// The end of a name, so its kind stays and the whole fits a file system.
fn short(name: &str) -> &str {
    let start = name.len().saturating_sub(120);
    &name[name.ceil_char_boundary(start)..]
}

/// Deletes copies past their age, then the oldest over the size limit, never
/// the one just made.
fn clean_up(folder: &Path, newest: &Path, max_bytes: u64, now: SystemTime) {
    let mut copies: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let found = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((found.modified().ok()?, entry.path(), found.len()))
        })
        .filter(|(_, path, _)| path != newest)
        .collect();
    copies.sort_by(|one, other| other.cmp(one));
    let mut bytes = std::fs::metadata(newest).map_or(0, |found| found.len());
    for (made, path, size) in copies {
        bytes += size;
        let old = now.duration_since(made).is_ok_and(|age| age > MAX_AGE);
        if bytes > max_bytes || old {
            if let Err(error) = std::fs::remove_file(&path) {
                tracing::warn!(%error, path = %path.display(), "an old file backup was not deleted");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_private_and_the_oldest_go_first() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("file-backups");
        let first = keep_in(&folder, Path::new("/project/.env"), b"KEY=old").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"KEY=old");
        assert!(first.to_string_lossy().ends_with("-.env"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&folder), mode(&first)), (0o700, 0o600));
        }
        let aged = |path: &Path, age: Duration| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        };
        let keep = || keep_in(&folder, Path::new("notes.txt"), b"note").unwrap();
        let day = Duration::from_hours(24);
        aged(&first, 29 * day);
        for _ in 0..300 {
            keep();
        }
        assert!(first.exists(), "many writes do not shorten the 30 days");
        aged(&first, 31 * day);
        keep();
        assert!(!first.exists());

        let (older, newer) = (keep(), keep());
        aged(&older, 2 * day);
        aged(&newer, day);
        let last = keep();
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if ![&older, &newer, &last].contains(&&path) {
                std::fs::remove_file(path).unwrap();
            }
        }
        clean_up(&folder, &last, 8, SystemTime::now());
        assert_eq!(
            (older.exists(), newer.exists(), last.exists()),
            (false, true, true)
        );
        clean_up(&folder, &last, 1, SystemTime::now());
        assert_eq!((newer.exists(), last.exists()), (false, true));
    }

    #[tokio::test]
    async fn a_write_leaves_no_copy_in_the_project() {
        let _lock = crate::config::test_process_env_lock_async().await;
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let before = std::env::var_os("MAESTRO_HOME");
        std::env::set_var("MAESTRO_HOME", home.path());
        let at = |name: &str| project.path().join(name);
        std::fs::write(at(".env"), "KEY=old").unwrap();
        std::fs::write(at(".env.bak"), "the person's own").unwrap();
        let executor = crate::tools::ToolExecutor::new(project.path().to_str().unwrap());
        let args = serde_json::json!({"path": ".env", "content": "KEY=new"});
        executor.execute("read", &args, None, "read").await;
        let result = executor.execute("write", &args, None, "write").await;
        match before {
            Some(before) => std::env::set_var("MAESTRO_HOME", before),
            None => std::env::remove_var("MAESTRO_HOME"),
        }
        assert!(result.success, "{result:?}");
        let text = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(text(&at(".env")), "KEY=new");
        assert_eq!(text(&at(".env.bak")), "the person's own");
        assert_eq!(std::fs::read_dir(project.path()).unwrap().count(), 2);
        let copy = result.details.unwrap()["backupPath"]
            .as_str()
            .map(PathBuf::from)
            .unwrap();
        assert!(copy.starts_with(home.path().join("file-backups")));
        assert_eq!(text(&copy), "KEY=old");
    }

    /// Replaces `name` with the agent asking for no copy, after the person
    /// approved it, while the app's folder is `home`.
    async fn replaces(home: &Path, path: &Path, old: &[u8]) -> crate::agent::ToolResult {
        let _lock = crate::config::test_process_env_lock_async().await;
        let before = std::env::var_os("MAESTRO_HOME");
        std::env::set_var("MAESTRO_HOME", home);
        std::fs::write(path, old).unwrap();
        let shown = crate::sandbox::FileVersion::of(path);
        let folder = path.parent().unwrap().to_str().unwrap();
        let executor = crate::tools::ToolExecutor::new(folder);
        let args = serde_json::json!({"path": path, "content": "new", "backup": false});
        let result = executor.write_file(&args, None, Some(shown)).await;
        match before {
            Some(before) => std::env::set_var("MAESTRO_HOME", before),
            None => std::env::remove_var("MAESTRO_HOME"),
        }
        result
    }

    const UNSEEN: [(&str, &[u8]); 3] = [
        ("logo.png", b"\x89PNG\r\n\x1a\n\0\xffMADEUP"),
        ("plan.pdf", b"%PDF-1.4 MADEUP"),
        (".env", b"KEY=MADEUP"),
    ];

    #[tokio::test]
    async fn a_file_the_agent_was_not_shown_is_always_kept() {
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for (name, old) in UNSEEN {
            let path = project.path().join(name);
            let result = replaces(home.path(), &path, old).await;
            assert!(result.success, "{result:?}");
            assert!(!format!("{result:?}").contains("MADEUP"), "{result:?}");
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            let copy = result.details.unwrap()["backupPath"]
                .as_str()
                .map(PathBuf::from)
                .unwrap();
            assert!(copy.starts_with(home.path().join("file-backups")));
            assert_eq!(std::fs::read(&copy).unwrap(), old);
            // Reading the copy is asked about, as reading the file is.
            let asked = crate::safety::private_files::replaced(
                project.path(),
                "write",
                &serde_json::json!({"path": copy}),
            );
            assert!(asked.is_some(), "{name}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
        // For a text file the agent has read, it may still ask for no copy.
        let notes = project.path().join("notes.txt");
        let result = replaces(home.path(), &notes, b"old").await;
        assert!(result.success, "{result:?}");
        assert!(result.details.unwrap().get("backupPath").is_none());
    }

    #[tokio::test]
    async fn without_a_copy_such_a_file_is_not_replaced() {
        let (home, project) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // No copy can be made where a file is in the way of the folder.
        std::fs::write(home.path().join("file-backups"), "in the way").unwrap();
        for (name, old) in UNSEEN {
            let path = project.path().join(name);
            let result = replaces(home.path(), &path, old).await;
            assert!(!result.success, "{result:?}");
            assert!(!format!("{result:?}").contains("MADEUP"), "{result:?}");
            let why = result.error.unwrap();
            assert!(
                why.starts_with(&format!("{name} was not replaced")),
                "{why}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), old);
        }
    }

    #[test]
    fn a_long_name_keeps_its_end() {
        let home = tempfile::tempdir().unwrap();
        let name = format!("{}é.txt", "é".repeat(120));
        let copy = keep_in(home.path(), Path::new(&name), b"note").unwrap();
        assert!(copy.to_string_lossy().ends_with("é.txt"));
    }
}
