//! Which files are private, and which of them a step would read.
//!
//! One rule for every tool: a file is judged by where it really is, after
//! links are followed, as well as by the name it was asked for.
//!
//! This looks at what a step says it will read. A program the step starts can
//! still open any file this account can, which only a system sandbox stops.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use wait_timeout::ChildExt;

use crate::tools::MAX_READ_SIZE_BYTES;

use super::bash_analyzer::{ParsedCommand, analyze_bash_command, tokenize};

mod copies;

/// Sign-in files, browser data and keychains, wherever they are.
const PRIVATE_PLACES: &[&str] = &[
    ".env",
    ".ssh",
    "id_rsa",
    "id_ed25519",
    ".aws/credentials",
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".pgpass",
    // The old copies of files the agent replaced, private ones among them.
    "file-backups/",
    // Keychains
    "library/keychains",
    ".keychain",
    ".local/share/keyrings",
    // Browsers
    "library/application support/google/chrome",
    "library/application support/chromium",
    "library/application support/arc/",
    "library/application support/bravesoftware",
    "library/application support/microsoft edge",
    "library/application support/vivaldi",
    "library/application support/com.operasoftware",
    "library/application support/firefox",
    "library/safari",
    "library/cookies",
    "library/containers/com.apple.safari",
    "cookies.binarycookies",
    ".config/google-chrome",
    ".config/chromium",
    ".config/bravesoftware",
    ".config/microsoft-edge",
    ".config/vivaldi",
    ".mozilla/firefox",
    "appdata/local/google/chrome",
    "appdata/local/microsoft/edge",
    "appdata/roaming/mozilla",
    "cookies.sqlite",
    "logins.json",
    "key4.db",
];

/// Words in a name that suggest it holds a secret.
const PRIVATE_WORDS: &[&str] = &["credentials", "secrets", "token", "password"];

/// Code and pages about secrets, such as `tokenizer.rs`. A search of a whole
/// folder would otherwise ask in nearly every project.
const SOURCE_KINDS: &[&str] = &[
    "c", "cc", "cpp", "cs", "css", "dart", "ex", "go", "h", "hpp", "html", "java", "js", "jsx",
    "kt", "md", "mdx", "mjs", "cjs", "php", "proto", "py", "rb", "rs", "scala", "scss", "svelte",
    "swift", "ts", "tsx", "vue",
];

const MAX_LISTED: usize = 200_000;
const LIST_TIME: Duration = Duration::from_secs(5);

/// What a step would read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reads {
    /// Nothing private.
    Clear,
    /// These private files, at their real places.
    Private(Vec<PathBuf>),
    /// It cannot be told, and why.
    Unclear(&'static str),
}

/// Whether a name alone marks a file as private.
pub(super) fn is_private_name(path: &Path) -> bool {
    let path = plain(path);
    PRIVATE_PLACES
        .iter()
        .chain(PRIVATE_WORDS)
        .any(|pattern| path.contains(pattern))
}

/// The same for a file found by searching a folder.
fn is_private_in_search(path: &Path) -> bool {
    let name = plain(path);
    let is_source = path.extension().is_some_and(|kind| {
        SOURCE_KINDS.contains(&kind.to_string_lossy().to_ascii_lowercase().as_str())
    });
    // Git names its own files after branches.
    let in_git = path.components().any(|part| part.as_os_str() == ".git");
    PRIVATE_PLACES.iter().any(|pattern| name.contains(pattern))
        || (!is_source && !in_git && PRIVATE_WORDS.iter().any(|word| name.contains(word)))
}

fn plain(path: &Path) -> String {
    path.to_string_lossy().to_lowercase().replace('\\', "/")
}

/// The real place of `path` when it is private. Links are followed.
pub(super) fn private_file(workspace: &Path, path: &Path) -> Option<PathBuf> {
    let asked = workspace.join(path);
    let real = dunce::canonicalize(&asked).ok()?;
    let root = dunce::canonicalize(workspace).ok()?;
    // Inside the project only the part below it counts, so a project that is
    // itself called `token-service` is not private.
    let named = asked
        .strip_prefix(workspace)
        .or_else(|_| asked.strip_prefix(&root))
        .unwrap_or(&asked);
    let placed = real.strip_prefix(&root).unwrap_or(&real);
    (is_private_name(named) || is_private_name(placed) || copies::is_known(&real)).then_some(real)
}

/// What `tool` would read with `args`.
pub(crate) fn reads(workspace: &Path, tool: &str, args: &Value) -> Reads {
    let text = |name: &str| args.get(name).and_then(Value::as_str);
    match tool.to_ascii_lowercase().as_str() {
        "read" | "read_image" => one(workspace, text("file_path").or_else(|| text("path"))),
        "bash" | "shell" | "execute" => {
            text("command").map_or(Reads::Clear, |command| command_reads(workspace, command))
        }
        "background_tasks" if text("action") == Some("start") => {
            text("command").map_or(Reads::Clear, |command| command_reads(workspace, command))
        }
        "grep" => search_reads(workspace, &[text("path").unwrap_or(".").into()], &[]),
        "search" | "parallel_ripgrep" => {
            let folder = workspace.join(text("cwd").unwrap_or_default());
            let mut places = texts(args.get("paths").or_else(|| args.get("path")));
            if places.is_empty() {
                places.push(".".into());
            }
            let mut flags: Vec<OsString> = Vec::new();
            for glob in texts(args.get("glob")) {
                flags.extend(["-g".into(), glob]);
            }
            let set = |name: &str| args.get(name).and_then(Value::as_bool);
            if set("includeHidden") == Some(true) {
                flags.push("--hidden".into());
            }
            if set("useGitIgnore") == Some(false) {
                flags.push("--no-ignore".into());
            }
            let places: Vec<OsString> = places
                .into_iter()
                .map(|place| folder.join(place).into_os_string())
                .collect();
            search_reads(workspace, &places, &flags)
        }
        "diff" => changed_files(workspace, text("target").unwrap_or("HEAD"), text("path")),
        "explore" => {
            let steps = args.get("operations").and_then(Value::as_array);
            steps.into_iter().flatten().fold(Reads::Clear, |all, step| {
                let (Some(tool), Some(args)) =
                    (step.get("tool").and_then(Value::as_str), step.get("args"))
                else {
                    return all;
                };
                if tool.eq_ignore_ascii_case("explore") {
                    return Reads::Unclear("This search contains another search");
                }
                all.and(reads(workspace, tool, args))
            })
        }
        _ => Reads::Clear,
    }
}

/// The private files a step is about to read, as full paths. Their contents
/// are remembered, so a copy made later is private too.
pub(crate) fn note_reads(workspace: &Path, tool: &str, args: &Value) -> Vec<String> {
    let Reads::Private(files) = reads(workspace, tool, args) else {
        return Vec::new();
    };
    for file in &files {
        copies::remember(file);
    }
    files
        .iter()
        .map(|file| file.to_string_lossy().into_owned())
        .collect()
}

impl Reads {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Private(mut files), Self::Private(more)) => {
                files.extend(more);
                files.sort();
                files.dedup();
                Self::Private(files)
            }
            (Self::Private(files), _) | (_, Self::Private(files)) => Self::Private(files),
            (Self::Unclear(why), _) | (_, Self::Unclear(why)) => Self::Unclear(why),
            (Self::Clear, Self::Clear) => Self::Clear,
        }
    }

    fn of(files: Vec<PathBuf>) -> Self {
        if files.is_empty() {
            Self::Clear
        } else {
            Self::Private(files).and(Self::Private(Vec::new()))
        }
    }

    /// Why this has to be asked about, naming the real files.
    pub(super) fn question(&self) -> Option<String> {
        match self {
            Self::Clear => None,
            Self::Unclear(why) => Some((*why).to_owned()),
            Self::Private(files) => {
                let shown: Vec<_> = files
                    .iter()
                    .take(3)
                    .map(|file| file.to_string_lossy())
                    .collect();
                let more = match files.len().saturating_sub(shown.len()) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                Some(format!("Reads private files: {}{more}", shown.join(", ")))
            }
        }
    }
}

/// The private file a `write` would replace as a whole.
pub(crate) fn replaced(workspace: &Path, tool: &str, args: &Value) -> Option<PathBuf> {
    if !tool.eq_ignore_ascii_case("write") {
        return None;
    }
    private_file(workspace, &written(workspace, args)?)
}

/// The file a `write` with `args` is for, as the write itself finds it.
fn written(workspace: &Path, args: &Value) -> Option<PathBuf> {
    let path = args.get("file_path").or_else(|| args.get("path"))?;
    crate::tools::resolve_tool_path(&workspace.to_string_lossy(), path.as_str()?)
        .ok()
        .map(PathBuf::from)
}

/// Why a person is asked before a `write` replaces a whole file, in every
/// permission setting: the agent was not, or cannot be, shown what is in it.
pub(crate) fn asks_to_replace(workspace: &Path, tool: &str, args: &Value) -> Option<String> {
    if let Some(file) = replaced(workspace, tool, args) {
        return Some(format!(
            "Replaces the whole of a private file: {}",
            file.display()
        ));
    }
    let file = written(workspace, args).filter(|_| tool.eq_ignore_ascii_case("write"))?;
    cannot_be_shown(&file).then(|| {
        format!(
            "Replaces the whole of a file the agent cannot read as text: {}",
            file.display()
        )
    })
}

/// True for an image, a PDF or another file whose text is not all there is.
/// One too large to read, or that this account may not open, is not replaced.
pub(crate) fn cannot_be_shown(path: &Path) -> bool {
    let is_pdf = path
        .extension()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("pdf"));
    let fits = std::fs::metadata(path)
        .is_ok_and(|file| file.is_file() && file.len() <= MAX_READ_SIZE_BYTES);
    fits && std::fs::File::open(path).is_ok() && (is_pdf || !is_text(path))
}

/// Whether the `read` tool can show this file as text.
pub(crate) fn is_text(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| {
        !bytes.iter().take(2048).any(|byte| *byte == 0) && std::str::from_utf8(&bytes).is_ok()
    })
}

fn one(workspace: &Path, path: Option<&str>) -> Reads {
    Reads::of(
        path.and_then(|path| private_file(workspace, Path::new(path)))
            .into_iter()
            .collect(),
    )
}

fn texts(value: Option<&Value>) -> Vec<OsString> {
    match value {
        Some(Value::String(text)) => vec![text.into()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(OsString::from)
            .collect(),
        _ => Vec::new(),
    }
}

/// The private files a search of `places` would open. ripgrep lists them
/// itself, so its own rules for hidden and ignored files hold.
fn search_reads(workspace: &Path, places: &[OsString], flags: &[OsString]) -> Reads {
    let named: Vec<PathBuf> = places
        .iter()
        .filter_map(|place| private_file(workspace, Path::new(place)))
        .collect();
    if !named.is_empty() {
        return Reads::of(named);
    }
    let folders: Vec<&OsString> = places
        .iter()
        .filter(|place| workspace.join(place).is_dir())
        .collect();
    if folders.is_empty() {
        return Reads::Clear;
    }
    let mut list = Command::new("rg");
    list.args(flags)
        .args(["--files", "--null", "--no-messages", "--"])
        .args(&folders);
    match listed(workspace, list) {
        Listed::Files(files) => private_among(workspace, &files),
        Listed::Failed => walked_reads(
            workspace,
            folders.iter().map(|folder| workspace.join(folder)),
            false,
        ),
        Listed::TooMany => Reads::Unclear(TOO_MANY),
    }
}

const TOO_MANY: &str = "This searches too many files to check for private ones first";

fn private_among(workspace: &Path, files: &[PathBuf]) -> Reads {
    let root = dunce::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    Reads::of(
        files
            .iter()
            .map(|file| workspace.join(file))
            .filter(|file| {
                let inside = file
                    .strip_prefix(workspace)
                    .or_else(|_| file.strip_prefix(&root))
                    .unwrap_or(file);
                is_private_in_search(inside) || copies::is_known(file)
            })
            .map(|file| dunce::canonicalize(&file).unwrap_or(file))
            .collect(),
    )
}

enum Listed {
    Files(Vec<PathBuf>),
    /// The program is missing or listed nothing because it failed, so private
    /// files may be there.
    Failed,
    TooMany,
}

/// Runs a command that prints file names with a zero byte between them.
fn listed(folder: &Path, mut command: Command) -> Listed {
    let Ok(mut output) = tempfile::tempfile() else {
        return Listed::TooMany;
    };
    let Ok(stdout) = output.try_clone() else {
        return Listed::TooMany;
    };
    let Ok(mut child) = command
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
    else {
        return Listed::Failed;
    };
    let Ok(Some(ended)) = child.wait_timeout(LIST_TIME) else {
        // It may have ended by itself in between, which is fine too.
        let _ = child.kill();
        let _ = child.wait();
        return Listed::TooMany;
    };
    let mut names = Vec::new();
    let read = std::io::Seek::rewind(&mut output)
        .and_then(|()| std::io::Read::read_to_end(&mut output, &mut names));
    if read.is_err() {
        return Listed::TooMany;
    }
    let files: Vec<PathBuf> = names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| PathBuf::from(String::from_utf8_lossy(name).into_owned()))
        .collect();
    if files.is_empty() && !ended.success() {
        return Listed::Failed;
    }
    if files.len() > MAX_LISTED {
        return Listed::TooMany;
    }
    Listed::Files(files)
}

/// Everything below some folders, as `grep -r` reads it. With `follow`, also
/// the folders that links lead to, as `grep -R` and `rg -L` do.
fn walked_reads(workspace: &Path, folders: impl Iterator<Item = PathBuf>, follow: bool) -> Reads {
    let started = Instant::now();
    let mut waiting: Vec<PathBuf> = folders.collect();
    let mut files = Vec::new();
    let mut private = Vec::new();
    let mut followed = HashSet::new();
    while let Some(folder) = waiting.pop() {
        // A folder that cannot be opened cannot be searched either.
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if files.len() > MAX_LISTED || started.elapsed() > LIST_TIME {
                return Reads::Unclear(TOO_MANY);
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => waiting.push(entry.path()),
                Ok(kind) if kind.is_symlink() => {
                    private.extend(private_file(workspace, &entry.path()));
                    let linked = dunce::canonicalize(entry.path()).ok();
                    waiting.extend(linked.filter(|linked| {
                        follow && linked.is_dir() && followed.insert(linked.clone())
                    }));
                }
                _ => files.push(entry.path()),
            }
        }
    }
    private_among(workspace, &files).and(Reads::of(private))
}

/// The private files `git diff` would show.
fn changed_files(workspace: &Path, target: &str, path: Option<&str>) -> Reads {
    if target.starts_with('-') {
        return Reads::Clear;
    }
    let mut list = Command::new("git");
    list.args(["-c", "core.fsmonitor=false", "-c", "diff.relative=false"])
        .args(["diff", "--no-ext-diff", "--name-only", "-z", target, "--"])
        .args(path);
    match listed(workspace, list) {
        Listed::Files(files) => Reads::of(
            files
                .into_iter()
                .filter(|file| is_private_in_search(file))
                // Git counts from the top of the repository. A deleted file
                // has no real place, so its name stands.
                .map(|file| dunce::canonicalize(workspace.join(&file)).unwrap_or(file))
                .collect(),
        ),
        Listed::Failed => Reads::Clear,
        Listed::TooMany => Reads::Unclear("The changed files could not be checked first"),
    }
}

const OUTSIDE: &str = "This command reads outside the project folder";
const HISTORY: &str = "This command shows file contents from the project's history";

fn command_reads(workspace: &Path, command: &str) -> Reads {
    let home = dirs::home_dir();
    let root = dunce::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let words = words(command);
    // `cd` and `git -C` change where later names are looked up.
    let mut bases = vec![workspace.to_path_buf()];
    for pair in words.windows(2) {
        if pair[0] == "cd" || pair[0] == "-C" {
            bases.push(workspace.join(expand_home(&pair[1], home.as_deref())));
        }
    }

    let mut private = Vec::new();
    let mut outside = false;
    for word in &words {
        // Also the value in `--file=name` and `-fname`.
        let value = word.split_once('=').map(|(_, value)| value);
        let attached = word.starts_with('-').then(|| word.get(2..)).flatten();
        for name in [Some(word.as_str()), value, attached]
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty() && *name != "/dev/null")
        {
            let path = expand_home(name, home.as_deref());
            for base in &bases {
                let Ok(real) = dunce::canonicalize(base.join(&path)) else {
                    continue;
                };
                match private_file(workspace, &base.join(&path)) {
                    Some(file) => private.push(file),
                    None => outside |= !real.starts_with(&root),
                }
            }
        }
    }

    let found = analyze_bash_command(command)
        .commands
        .iter()
        .map(|command| folder_reads(workspace, &bases, command))
        .fold(Reads::of(private), Reads::and);
    if outside {
        found.and(Reads::Unclear(OUTSIDE))
    } else {
        found
    }
}

/// The words of a command, and the names next to `<`, `;` and the like.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    for token in tokenize(&command.replace('\n', " ; ")) {
        let pieces: Vec<String> = token
            .split(['<', '>', ';', '|', '&', '(', ')'])
            .filter(|piece| !piece.is_empty() && *piece != token)
            .map(str::to_owned)
            .collect();
        words.push(token);
        words.extend(pieces);
    }
    words
}

fn expand_home(name: &str, home: Option<&Path>) -> PathBuf {
    let rest = ["~/", "$HOME/", "${HOME}/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix));
    match (rest, home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(name),
    }
}

/// What one command reads beyond the files it names.
fn folder_reads(workspace: &Path, bases: &[PathBuf], command: &ParsedCommand) -> Reads {
    let has = |short: char, long: &str| {
        command.args.iter().any(|arg| {
            arg == long
                || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(short))
        })
    };
    let folders = || {
        let named: Vec<PathBuf> = bases
            .iter()
            .flat_map(|base| command.args.iter().map(move |arg| base.join(arg)))
            .filter(|path| path.is_dir())
            .collect();
        // One word is what to search for, even when a folder has that name.
        let one_word = command
            .args
            .iter()
            .filter(|arg| !arg.starts_with('-'))
            .count()
            < 2;
        let names_file = bases
            .iter()
            .any(|base| command.args.iter().any(|arg| base.join(arg).is_file()));
        if one_word || (named.is_empty() && !names_file) {
            bases.iter().cloned().chain(named).collect::<Vec<_>>()
        } else {
            named
        }
    };
    match command.program.to_ascii_lowercase().as_str() {
        "rg" | "ag" if has('L', "--follow") => walked_reads(workspace, folders().into_iter(), true),
        "rg" | "ag" if !has('\0', "--files") => {
            let mut flags: Vec<OsString> = Vec::new();
            if has('.', "--hidden") || has('u', "--unrestricted") {
                flags.push("--hidden".into());
            }
            if has('u', "--no-ignore") {
                flags.push("--no-ignore".into());
            }
            let folders: Vec<OsString> = folders().into_iter().map(Into::into).collect();
            search_reads(workspace, &folders, &flags)
        }
        "grep" if has('r', "--recursive") || has('R', "--dereference-recursive") => {
            let follow = has('R', "--dereference-recursive");
            walked_reads(workspace, folders().into_iter(), follow)
        }
        "diff" if has('r', "--recursive") => walked_reads(workspace, folders().into_iter(), true),
        "git" => git_reads(workspace, command),
        _ => Reads::Clear,
    }
}

/// Git can show a private file that was committed, under any older name.
fn git_reads(workspace: &Path, command: &ParsedCommand) -> Reads {
    let after_paths = command.args.iter().position(|arg| arg == "--");
    let named: Vec<PathBuf> = command
        .args
        .iter()
        .enumerate()
        .filter_map(|(index, arg)| {
            if after_paths.is_some_and(|dashes| index > dashes) {
                Some(arg.as_str())
            } else {
                arg.split_once(':').map(|(_, path)| path)
            }
        })
        .filter(|path| is_private_name(Path::new(path)))
        .map(|path| workspace.join(path))
        .collect();
    if !named.is_empty() {
        return Reads::of(named);
    }
    let shows_contents = command.args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "show" | "diff" | "blame" | "cat-file" | "grep" | "-p" | "--patch"
        )
    });
    let only_names = command.args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--stat"
                | "--numstat"
                | "--shortstat"
                | "--name-only"
                | "--name-status"
                | "--raw"
                | "--summary"
                | "--no-patch"
                | "--quiet"
        )
    });
    if shows_contents && !only_names {
        Reads::Unclear(HISTORY)
    } else {
        Reads::Clear
    }
}

#[cfg(test)]
#[path = "private_files_tests.rs"]
mod tests;
