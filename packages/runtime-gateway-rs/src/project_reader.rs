//! What an automation may do with its project folder: read it, and nothing else.
//!
//! The list of tools is fixed here. No model, project file, hook or setting
//! adds to it. Every path is resolved before it is compared with the folder,
//! and secret files are left out by name, from searches and Git too.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use maestro_dex_host::dex_loop::{ExecutorKind, GovernanceClass, ToolName, ToolSpec};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

const READ_FILE: &str = "read_file";
const LIST_FOLDER: &str = "list_folder";
const FIND_FILES: &str = "find_files";
const SEARCH_TEXT: &str = "search_text";
const GIT_STATUS: &str = "git_status";
const GIT_LOG: &str = "git_log";
const GIT_DIFF: &str = "git_diff";
/// The run cannot go on without a step it may not take.
pub(crate) const NEEDS_PERSON: &str = "needs_person";

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_SEARCHED_FILE_BYTES: u64 = 1024 * 1024;
const MAX_MATCHES: usize = 200;
const MAX_VISITED: usize = 50_000;
const MAX_CHANGED_FILES: usize = 300;
const SEARCH_TIME: Duration = Duration::from_secs(10);
const GIT_TIME: Duration = Duration::from_secs(30);
/// Installed or built files, which would crowd out the project's own.
const SKIPPED_FOLDERS: &[&str] = &["node_modules", "target", ".venv", "__pycache__"];

const SECRET_WORDS: &[&str] = &[
    "secret",
    "credential",
    "password",
    "passwd",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "private_key",
    "private-key",
    "privatekey",
    "service_account",
    "service-account",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "kubeconfig",
    "tfstate",
    "tfvars",
];
const SECRET_NAMES: &[&str] = &[
    ".git",
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".gcloud",
    "gcloud",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".pgpass",
    ".my.cnf",
    ".git-credentials",
    ".htpasswd",
    ".dockercfg",
    ".boto",
    ".s3cfg",
    ".terraformrc",
    "auth.json",
];
const SECRET_KINDS: &[&str] = &[
    "env", "pem", "key", "p8", "p12", "pfx", "jks", "keystore", "kdbx", "ppk", "asc", "gpg", "age",
];

/// Whether a path inside the folder is kept from the run, judged by name.
pub(crate) fn is_secret(path: &Path) -> bool {
    path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_lowercase();
        name.starts_with(".env")
            || SECRET_NAMES.contains(&name.as_str())
            || SECRET_WORDS.iter().any(|word| name.contains(word))
            || name
                .rsplit_once('.')
                .is_some_and(|(_, kind)| SECRET_KINDS.contains(&kind))
    })
}

/// Stops growing at the output limit and says so.
#[derive(Default)]
struct Output {
    text: String,
    cut: bool,
}

impl Output {
    fn push(&mut self, more: &str) -> bool {
        let end = more.floor_char_boundary(MAX_OUTPUT_BYTES - self.text.len());
        self.text.push_str(&more[..end]);
        self.cut |= end < more.len();
        !self.cut
    }

    fn finish(mut self, empty: &str) -> String {
        if self.text.is_empty() {
            self.text.push_str(empty);
        }
        if self.cut {
            self.text
                .push_str("\n[There was more. Narrow the request.]");
        }
        self.text
    }
}

/// Whether a folder is the person's home folder or holds it. Names and links
/// can hide that, so folders are compared by what they are.
pub(crate) fn holds_home(folder: &Path, home: Option<&Path>) -> bool {
    if folder.parent().is_none() {
        return true;
    }
    // Without a home folder to compare, no folder can be called safe.
    let Some(home) = home.and_then(|home| dunce::canonicalize(home).ok()) else {
        return true;
    };
    // macOS shows the same home under its data volume too.
    let on_volume = home
        .strip_prefix("/")
        .map(|home| Path::new("/System/Volumes/Data").join(home));
    let same_folder = |path: &Path| same_file(path, &home);
    home.starts_with(folder)
        || on_volume.is_ok_and(|path| path.starts_with(folder) && same_folder(&path))
        || home.ancestors().any(|above| {
            home.strip_prefix(above)
                .is_ok_and(|rest| same_folder(&folder.join(rest)))
        })
}

/// Where programs keep their data, in the home folder.
const APP_DATA: Option<&str> = if cfg!(target_os = "macos") {
    Some("library")
} else if cfg!(windows) {
    Some("appdata")
} else {
    None
};

/// Whether a folder in the home folder is for app or sign-in data. Only exact
/// names count, so a project called `token-service` is fine. macOS keeps cloud
/// drives in `Library`, and a folder inside one is a project like any other.
pub(crate) fn holds_private_data(folder: &Path, home: &Path, app_data: Option<&str>) -> bool {
    let Some(above) = folder.ancestors().find(|above| same_file(above, home)) else {
        return false;
    };
    let below = folder.strip_prefix(above).unwrap_or(folder);
    let names: Vec<_> = below
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let in_cloud_drive = matches!(
        names.as_slice(),
        ["library", "mobile documents", "com~apple~clouddocs", _, ..]
            | ["library", "cloudstorage", _, _, ..]
    );
    let in_app_data = app_data.is_some() && names.first().copied() == app_data;
    names.iter().any(|name| SECRET_NAMES.contains(name)) || (in_app_data && !in_cloud_drive)
}

/// Why an automation may not read a folder: the run's error and what the person
/// is told. Checked when the setting is saved and when a run starts.
pub(crate) fn refused(folder: &Path) -> Option<(&'static str, &'static str)> {
    let home = dirs::home_dir();
    if holds_home(folder, home.as_deref()) {
        return Some((
            "home_folder",
            "Choose a project folder. Your whole home folder can't be read.",
        ));
    }
    holds_private_data(folder, &home?, APP_DATA).then_some((
        "private_folder",
        "Choose a project folder. This one holds app or sign-in data.",
    ))
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |path| fs::metadata(path).map(|found| (found.dev(), found.ino()));
    matches!((id(a), id(b)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectReader {
    root: PathBuf,
    /// The run's private folder, for Git's own files.
    work: PathBuf,
}

impl ProjectReader {
    /// `root` is the folder the person set on the automation.
    pub(crate) fn open(root: &Path, work: &Path) -> Option<Self> {
        let root = dunce::canonicalize(root)
            .ok()
            .filter(|root| root.is_dir())?;
        Some(Self {
            root,
            work: work.to_path_buf(),
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) async fn run(&self, tool: &str, args: &Value) -> Result<String, String> {
        match tool {
            READ_FILE | LIST_FOLDER | FIND_FILES | SEARCH_TEXT => {
                let (reader, tool, args) = (self.clone(), tool.to_owned(), args.clone());
                tokio::task::spawn_blocking(move || match tool.as_str() {
                    READ_FILE => reader.read_file(&args),
                    LIST_FOLDER => reader.list_folder(&args),
                    FIND_FILES => reader.find_files(&args),
                    _ => reader.search_text(&args),
                })
                .await
                .map_err(|_| "the read stopped unexpectedly".to_owned())?
            }
            GIT_STATUS => self.git_status().await,
            GIT_LOG => self.git_log().await,
            GIT_DIFF => self.git_diff(args).await,
            _ => Err(format!("{tool} is not available to this automation")),
        }
    }

    /// The real path of something in the folder, and its path from the folder.
    fn resolve(&self, text: &str) -> Result<(PathBuf, PathBuf), String> {
        // One answer for a missing path and one elsewhere, so it says nothing
        // about what exists outside the folder.
        const OUTSIDE: &str = "there is no such file or folder in the project";
        let asked = Path::new(text);
        let inside = asked.strip_prefix(&self.root).unwrap_or(asked);
        if is_secret(inside) {
            return Err("that file may hold secrets, so automations cannot read it".into());
        }
        if inside.components().any(|part| {
            !matches!(
                part,
                Component::Normal(_) | Component::CurDir | Component::ParentDir
            )
        }) {
            return Err(OUTSIDE.into());
        }
        let real = dunce::canonicalize(self.root.join(inside));
        let real = real.map_err(|_| OUTSIDE.to_owned())?;
        let Ok(relative) = real.strip_prefix(&self.root).map(Path::to_path_buf) else {
            return Err(OUTSIDE.into());
        };
        // A plain name can be a link to a secret file.
        if is_secret(&relative) {
            return Err("that file may hold secrets, so automations cannot read it".into());
        }
        Ok((real, relative))
    }

    fn read_file(&self, args: &Value) -> Result<String, String> {
        let (path, _) = self.resolve(text_arg(args, "path")?)?;
        let first = args
            .get("start_line")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let text = read_text(&path, u64::MAX)?;
        let mut output = Output::default();
        for line in text
            .split_inclusive('\n')
            .skip(usize::try_from(first - 1).unwrap_or(usize::MAX))
        {
            if !output.push(line) {
                break;
            }
        }
        Ok(output.finish("[empty]"))
    }

    fn list_folder(&self, args: &Value) -> Result<String, String> {
        let asked = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let (path, relative) = self.resolve(asked)?;
        let mut output = Output::default();
        for (name, is_folder) in entries(&path)? {
            if is_secret(&relative.join(&name)) {
                continue;
            }
            if !output.push(&format!("{name}{}\n", if is_folder { "/" } else { "" })) {
                break;
            }
        }
        Ok(output.finish("[empty]"))
    }

    fn find_files(&self, args: &Value) -> Result<String, String> {
        let wanted = text_arg(args, "name")?.to_lowercase();
        let mut output = Output::default();
        let mut found = 0;
        let whole = self.walk(|path, _| {
            let name = path.to_string_lossy();
            if name.to_lowercase().contains(&wanted) {
                found += 1;
                return output.push(&format!("{name}\n")) && found < MAX_MATCHES;
            }
            true
        });
        output.cut |= !whole;
        Ok(output.finish("[nothing found]"))
    }

    fn search_text(&self, args: &Value) -> Result<String, String> {
        let wanted = text_arg(args, "text")?.to_lowercase();
        let mut output = Output::default();
        let mut found = 0;
        let whole = self.walk(|path, real| {
            // Large and binary files are passed over.
            let Ok(text) = read_text(real, MAX_SEARCHED_FILE_BYTES) else {
                return true;
            };
            for (index, line) in text.lines().enumerate() {
                if line.to_lowercase().contains(&wanted) {
                    found += 1;
                    let line: String = line.trim().chars().take(300).collect();
                    let hit = format!("{}:{}: {line}\n", path.display(), index + 1);
                    if !output.push(&hit) || found >= MAX_MATCHES {
                        return false;
                    }
                }
            }
            true
        });
        output.cut |= !whole;
        Ok(output.finish("[nothing found]"))
    }

    /// Visits files without following links. `false` when it stopped early.
    fn walk(&self, mut visit: impl FnMut(&Path, &Path) -> bool) -> bool {
        let started = Instant::now();
        let mut folders = VecDeque::from([PathBuf::new()]);
        let mut visited = 0;
        while let Some(folder) = folders.pop_front() {
            let Ok(found) = entries(&self.root.join(&folder)) else {
                continue;
            };
            for (name, is_folder) in found {
                visited += 1;
                if visited > MAX_VISITED || started.elapsed() > SEARCH_TIME {
                    return false;
                }
                let path = folder.join(&name);
                let real = self.root.join(&path);
                if is_secret(&path) || real.is_symlink() {
                    continue;
                }
                if is_folder {
                    if !SKIPPED_FOLDERS.contains(&name.as_str()) {
                        folders.push_back(path);
                    }
                } else if !visit(&path, &real) {
                    return false;
                }
            }
        }
        true
    }

    async fn git_status(&self) -> Result<String, String> {
        let git = Git::open(&self.root, &self.work)?;
        let listed = git
            .run(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--ignore-submodules=all",
            ])
            .await?;
        let mut output = Output::default();
        for entry in listed.text.split('\0').filter(|entry| entry.len() > 3) {
            let (state, path) = entry.split_at(3);
            if !is_secret(Path::new(path)) && !output.push(&format!("{state}{path}\n")) {
                break;
            }
        }
        output.cut |= listed.cut;
        Ok(output.finish("[no changes]"))
    }

    async fn git_log(&self) -> Result<String, String> {
        let git = Git::open(&self.root, &self.work)?;
        let log = git
            .run(&[
                "log",
                "--max-count=50",
                "--no-patch",
                "--no-show-signature",
                "--date=iso",
                "--format=%h %ad %an%n%B",
            ])
            .await?;
        Ok(log.finish("[no commits]"))
    }

    async fn git_diff(&self, args: &Value) -> Result<String, String> {
        let mut commits = Vec::new();
        for name in ["from", "to"] {
            match args.get(name).and_then(Value::as_str) {
                // Only a commit: a folder's own id would show its files without
                // the folder name that marks them as secret.
                Some(commit) if is_commit(commit) => commits.push(format!("{commit}^{{commit}}")),
                Some(_) => return Err(format!("{name} must be a commit id, a branch or a tag")),
                None => {}
            }
        }
        if commits.is_empty() {
            commits.push("HEAD".to_owned());
        }
        let git = Git::open(&self.root, &self.work)?;
        let mut names = vec!["diff", "--name-only", "-z", "--no-renames"];
        names.extend(DIFF_OPTIONS);
        names.push("--end-of-options");
        names.extend(commits.iter().map(String::as_str));
        names.push("--");
        let changed = git.run(&names).await?;
        // Git gets the exact files to show, so one rule decides what is secret.
        let mut shown: Vec<String> = changed
            .text
            .split('\0')
            .filter(|path| !path.is_empty() && !is_secret(Path::new(path)))
            .map(|path| format!(":(top,literal){path}"))
            .collect();
        let more = changed.cut || shown.len() > MAX_CHANGED_FILES;
        shown.truncate(MAX_CHANGED_FILES);
        if changed.cut {
            // The last name may be half a name.
            shown.pop();
        }
        if shown.is_empty() {
            return Ok("[no changes]".into());
        }
        let mut patch = vec!["diff", "--no-renames"];
        patch.extend(DIFF_OPTIONS);
        patch.push("--end-of-options");
        patch.extend(commits.iter().map(String::as_str));
        patch.push("--");
        patch.extend(shown.iter().map(String::as_str));
        let mut output = git.run(&patch).await?;
        output.cut |= more;
        Ok(output.finish("[no changes]"))
    }
}

const DIFF_OPTIONS: [&str; 4] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--ignore-submodules=all",
];

fn is_commit(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && !text.starts_with('-')
        && !text.contains("..")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._/-~^".contains(&byte))
}

fn text_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("{name} is required"))
}

/// Names in a folder, sorted, and whether each is a folder itself.
fn entries(path: &Path) -> Result<Vec<(String, bool)>, String> {
    let mut found = fs::read_dir(path)
        .map_err(|_| "that folder could not be read".to_owned())?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let is_folder = entry.file_type().ok()?.is_dir();
            Some((entry.file_name().into_string().ok()?, is_folder))
        })
        .collect::<Vec<_>>();
    found.sort();
    Ok(found)
}

/// `path` is already resolved; a link put there since then is not followed.
fn read_text(path: &Path, limit: u64) -> Result<String, String> {
    let unreadable = |_| "that file could not be read".to_owned();
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file: File = options.open(path).map_err(unreadable)?;
    let details = file.metadata().map_err(unreadable)?;
    if !details.is_file() {
        return Err("that is not a file".into());
    }
    if details.len() > limit.min(16 * MAX_SEARCHED_FILE_BYTES) {
        return Err("that file is too large to read".into());
    }
    let mut bytes = Vec::new();
    file.take(16 * MAX_SEARCHED_FILE_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "that file could not be read".to_owned())?;
    if bytes.contains(&0) {
        return Err("that is not a text file".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Git over the project's history, without the project's Git settings.
///
/// Settings can name programs for Git to run: filters, diff tools, a file
/// watcher. So Git gets a directory of ours, with empty settings and copies of
/// what the three commands need, and only reads objects from the project.
struct Git {
    program: PathBuf,
    root: PathBuf,
    objects: PathBuf,
    home: crate::dex_chat::TurnDir,
}

impl Git {
    fn open(root: &Path, work: &Path) -> Result<Self, String> {
        let broken = |_| "the project's Git history could not be read".to_owned();
        let project = root.join(".git");
        let kind = fs::symlink_metadata(&project)
            .map_err(|_| "the project folder is not a Git repository".to_owned())?;
        let objects = project.join("objects");
        let inside = dunce::canonicalize(&objects).is_ok_and(|real| real == objects);
        // A linked worktree, a shared clone or a moved history keeps files in
        // another folder, which the person did not choose.
        if !kind.is_dir()
            || !inside
            || project.join("commondir").exists()
            || objects.join("info/alternates").exists()
            || has_link(&objects)
            || has_link(&objects.join("pack"))
        {
            return Err("this project keeps its Git history outside its folder".into());
        }
        let program = git_program(root).ok_or("Git is not installed")?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("git-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let home = crate::dex_chat::TurnDir(work.join(name));
        let ours = home.0.as_path();
        fs::create_dir_all(ours.join("info")).map_err(broken)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(ours, fs::Permissions::from_mode(0o700)).map_err(broken)?;
        }
        let settings = if cfg!(target_os = "macos") {
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tignorecase = true\n\tprecomposeunicode = true\n"
        } else {
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n"
        };
        fs::write(ours.join("config"), settings).map_err(broken)?;
        for name in ["HEAD", "index", "packed-refs", "shallow", "info/exclude"] {
            copy_plain(&project.join(name), &ours.join(name)).map_err(broken)?;
        }
        copy_refs(&project.join("refs"), &ours.join("refs"), 0).map_err(broken)?;
        Ok(Self {
            program,
            root: root.to_path_buf(),
            objects,
            home,
        })
    }

    async fn run(&self, args: &[&str]) -> Result<Output, String> {
        let failed = |_| "Git could not run".to_owned();
        let mut child = tokio::process::Command::new(&self.program)
            .arg("--no-pager")
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home.0)
            .env("LC_ALL", "C")
            .env("GIT_DIR", &self.home.0)
            .env("GIT_WORK_TREE", &self.root)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        let stdout = child.stdout.take().ok_or("Git could not run")?;
        let read = async {
            let mut bytes = Vec::new();
            stdout
                .take(MAX_OUTPUT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(failed)?;
            let cut = bytes.len() > MAX_OUTPUT_BYTES;
            if !cut && !child.wait().await.map_err(failed)?.success() {
                return Err("Git could not answer that".to_owned());
            }
            let mut output = Output::default();
            output.push(&String::from_utf8_lossy(&bytes));
            output.cut |= cut;
            Ok(output)
        };
        tokio::time::timeout(GIT_TIME, read)
            .await
            .map_err(|_| "Git took too long".to_owned())?
    }
}

fn has_link(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
    })
}

/// Copies a file that exists. A link is left behind, so nothing outside the
/// project is read.
fn copy_plain(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(from) {
        Ok(details) if details.is_file() => fs::copy(from, to).map(drop),
        _ => Ok(()),
    }
}

fn copy_refs(from: &Path, to: &Path, depth: usize) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    if depth > 16 || from.is_symlink() {
        return Ok(());
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_refs(&entry.path(), &target, depth + 1)?;
        } else {
            copy_plain(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The person's Git. One inside the project, or found through a relative
/// `PATH` entry, would be the project's to choose.
fn git_program(root: &Path) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join("git"))
        .filter_map(|git| dunce::canonicalize(&git).ok().map(|real| (git, real)))
        .find(|(git, real)| real.is_file() && !git.starts_with(root) && !real.starts_with(root))
        .map(|(git, _)| git)
}

/// Everything a run with project access is offered.
pub(crate) fn tools() -> Vec<ToolSpec> {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    };
    let path = text("Path from the project folder");
    [
        (
            READ_FILE,
            "Read a text file in the project.",
            object(
                json!({ "path": path, "start_line": { "type": "integer", "minimum": 1 } }),
                &["path"],
            ),
        ),
        (
            LIST_FOLDER,
            "List a folder in the project. Without a path, lists the project folder.",
            object(json!({ "path": path }), &[]),
        ),
        (
            FIND_FILES,
            "Find project files whose path contains some text. Installed and built folders are skipped.",
            object(json!({ "name": text("Part of a file's path") }), &["name"]),
        ),
        (
            SEARCH_TEXT,
            "Find lines in project files that contain some plain text. Installed and built folders are skipped.",
            object(json!({ "text": text("Text to look for, in any case") }), &["text"]),
        ),
        (
            GIT_STATUS,
            "Show which project files changed since the last commit.",
            object(json!({}), &[]),
        ),
        (
            GIT_LOG,
            "Show the project's last 50 commits and their messages.",
            object(json!({}), &[]),
        ),
        (
            GIT_DIFF,
            "Show changes in the project: since the last commit, since `from`, or between `from` and `to`.",
            object(
                json!({ "from": text("Commit, branch or tag"), "to": text("Commit, branch or tag") }),
                &[],
            ),
        ),
        (
            NEEDS_PERSON,
            "Stop because the task needs a step you cannot take, such as changing a file, running a command, using the network or reading a secret file. Says which step; the person decides.",
            object(json!({ "step": text("The one step needed, in plain words") }), &["step"]),
        ),
    ]
    .into_iter()
    .map(|(name, description, schema)| ToolSpec {
        name: ToolName::new(name),
        label: name.to_owned(),
        description: description.to_owned(),
        schema,
        read_only: true,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::Client,
    })
    .collect()
}

#[cfg(test)]
#[path = "project_reader_tests.rs"]
mod tests;
