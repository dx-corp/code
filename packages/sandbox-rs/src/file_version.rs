//! What a path held at one moment, so a later write can tell whether it still
//! does.

use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest as _, Sha256};

type Fingerprint = [u8; 32];

/// A path's real folder and what its last name held there. Keeps a keyed
/// fingerprint and never the text. The key lives only in this process, so a
/// fingerprint says nothing about a short secret to anyone who sees it.
#[derive(Clone, PartialEq, Eq)]
pub struct FileVersion {
    pub(crate) folder: PathBuf,
    pub(crate) entry: Entry,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    Missing,
    File(Fingerprint),
    /// A link is replaced itself, but a person is shown what it leads to.
    Link(PathBuf, Option<Fingerprint>),
    /// A folder, a device, or something this account cannot read.
    Unknown,
}

impl fmt::Debug for FileVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.entry {
            Entry::Missing => "FileVersion(missing)",
            Entry::File(_) => "FileVersion(file)",
            Entry::Link(..) => "FileVersion(link)",
            Entry::Unknown => "FileVersion(unknown)",
        })
    }
}

impl FileVersion {
    pub fn of(path: &Path) -> Self {
        let folder = real_folder(path.parent().unwrap_or(Path::new("")));
        let entry = path
            .file_name()
            .map_or(Entry::Unknown, |name| Entry::at(&folder.join(name)));
        Self { folder, entry }
    }

    /// The version of a file nothing is known about.
    pub fn unknown() -> Self {
        Self {
            folder: PathBuf::new(),
            entry: Entry::Unknown,
        }
    }

    /// False when the path holds something no later look can be compared with.
    pub fn is_known(&self) -> bool {
        self.entry != Entry::Unknown
    }
}

impl Entry {
    pub(crate) fn at(path: &Path) -> Self {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Self::Missing,
            Err(_) => return Self::Unknown,
        };
        if metadata.is_symlink() {
            return fs::read_link(path).map_or(Self::Unknown, |to| Self::Link(to, file(path)));
        }
        file(path).map_or(Self::Unknown, Self::File)
    }
}

/// The fingerprint of the ordinary file `path` leads to.
fn file(path: &Path) -> Option<Fingerprint> {
    // Opening a pipe would wait for its other end.
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    static KEY: OnceLock<Fingerprint> = OnceLock::new();
    let mut hasher = Sha256::new();
    hasher.update(KEY.get_or_init(rand::random));
    let mut file = File::open(path).ok()?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Some(hasher.finalize().into()),
            Ok(read) => hasher.update(&buffer[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// `folder` with its links followed. Folders that are not there yet keep the
/// names they will be made with.
pub(crate) fn real_folder(folder: &Path) -> PathBuf {
    if let Ok(real) = dunce::canonicalize(folder) {
        return real;
    }
    match (folder.parent(), folder.file_name()) {
        (Some(parent), Some(name)) => real_folder(parent).join(name),
        _ => folder.to_path_buf(),
    }
}
