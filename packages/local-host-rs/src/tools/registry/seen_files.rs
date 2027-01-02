//! Which version of each file the agent last saw, so that a write never
//! replaces a change it does not know about.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use super::{ToolExecutor, resolve_tool_path};
use crate::sandbox::FileVersion;
use crate::tools::background_tasks::BackgroundTaskScope;

/// Files above this size are not followed: each look reads the whole file.
const MAX_FILE_BYTES: u64 = super::MAX_READ_SIZE_BYTES;

/// Conversations followed at once. The one used longest ago is forgotten first.
const MAX_CONVERSATIONS: usize = 256;

/// Each message gets its own executor, so what a conversation has seen is kept here.
static CONVERSATIONS: Mutex<Vec<(BackgroundTaskScope, Arc<SeenFiles>)>> = Mutex::new(Vec::new());

/// One version of a file and the lines of it that were read.
type Parts = (FileVersion, Vec<Range<usize>>);

#[derive(Default)]
pub(super) struct SeenFiles {
    /// Files the agent knows all of.
    whole: Mutex<HashMap<PathBuf, FileVersion>>,
    /// The lines it has read so far of one version of the others.
    parts: Mutex<HashMap<PathBuf, Parts>>,
    reply: Mutex<Reply>,
}

/// The model reply whose steps run now, and the files they read. The model
/// wrote all of them before it saw any of those files.
#[derive(Default)]
struct Reply {
    name: Option<String>,
    read: HashMap<PathBuf, FileVersion>,
}

/// A file as it was just before a tool opened it.
pub(super) struct Look {
    path: String,
    version: FileVersion,
    kind: LookKind,
}

enum LookKind {
    /// All of it, or these lines once it is known how many there are.
    Read(Option<Lines>),
    /// Changes part of a file and keeps the rest as it finds it.
    Edit,
}

/// The part of a file a `read` asks for, worked out as that tool does.
struct Lines {
    offset: usize,
    limit: Option<usize>,
    mode: String,
}

impl Lines {
    fn of(args: &Value) -> Option<Self> {
        let number = |name: &str| args.get(name).and_then(Value::as_u64).map(|n| n as usize);
        let lines = Self {
            offset: number("offset").unwrap_or(1).max(1),
            limit: number("limit"),
            mode: args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("normal")
                .to_owned(),
        };
        (lines.offset > 1 || lines.limit.is_some()).then_some(lines)
    }

    fn out_of(&self, total: usize) -> Range<usize> {
        let count = self.limit.unwrap_or(total).min(total);
        let start = match self.mode.as_str() {
            "head" => 0,
            "tail" => total - count,
            _ => (self.offset - 1).min(total),
        };
        start..start.saturating_add(count).min(total)
    }
}

impl SeenFiles {
    /// The files this conversation has seen so far, in earlier messages too.
    pub(super) fn of_conversation(scope: &BackgroundTaskScope) -> Arc<Self> {
        let mut all = CONVERSATIONS.lock().unwrap_or_else(PoisonError::into_inner);
        let known = all.iter().position(|(other, _)| other == scope);
        let seen = known.map_or_else(Arc::default, |at| all.remove(at).1);
        if all.len() >= MAX_CONVERSATIONS {
            all.remove(0);
        }
        all.push((scope.clone(), Arc::clone(&seen)));
        seen
    }

    fn get(&self, path: &Path) -> Option<FileVersion> {
        let seen = self.whole.lock().unwrap_or_else(PoisonError::into_inner);
        seen.get(path).cloned()
    }

    /// Files read for the reply before this one count from now on.
    fn begin_reply(&self, name: &str) {
        let mut reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        if reply.name.as_deref() != Some(name) {
            reply.name = Some(name.to_owned());
            let mut seen = self.whole.lock().unwrap_or_else(PoisonError::into_inner);
            seen.extend(reply.read.drain());
        }
    }

    /// Remembers a `version` of `path` that the agent itself made.
    pub(super) fn record(&self, path: &str, version: FileVersion) {
        let files = with_target(path, version);
        let mut reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seen = self.whole.lock().unwrap_or_else(PoisonError::into_inner);
        for (path, version) in files {
            reply.read.remove(&path);
            seen.insert(path, version);
        }
    }

    /// Remembers a `version` of `path` that was read for the agent.
    fn record_read(&self, path: &str, version: FileVersion) {
        let files = with_target(path, version);
        let mut reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        if reply.name.is_some() {
            reply.read.extend(files);
        } else {
            let mut seen = self.whole.lock().unwrap_or_else(PoisonError::into_inner);
            seen.extend(files);
        }
    }

    /// Follows an edit that turned `before` into `now` and kept the rest.
    fn record_edit(&self, path: &str, before: &FileVersion, now: FileVersion) {
        let name = real_name(path);
        if self.get(&name).as_ref() == Some(before) {
            return self.record(path, now);
        }
        let reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        let read = reply.read.get(&name) == Some(before);
        drop(reply);
        // After someone else's change the agent still has to read it.
        if read {
            self.record_read(path, now);
        }
    }

    /// Remembers part of `version`. True once the parts are all of it.
    fn record_part(&self, path: &str, version: &FileVersion, lines: &Lines) -> bool {
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        // Changed while it was read: nobody can say which lines were shown.
        if FileVersion::of(Path::new(path)) != *version {
            return false;
        }
        let total = text.lines().count();
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        let (known, seen) = parts
            .entry(real_name(path))
            .or_insert_with(|| (version.clone(), Vec::new()));
        if known != version {
            *known = version.clone();
            seen.clear();
        }
        seen.push(lines.out_of(total));
        seen.sort_by_key(|part| part.start);
        let mut end = 0;
        for part in seen.iter() {
            if part.start > end {
                return false;
            }
            end = end.max(part.end);
        }
        end >= total
    }

    /// True when the agent has seen this file, by this name or through a link.
    fn knows(&self, path: &str) -> bool {
        self.get(&real_name(path)).is_some()
            || dunce::canonicalize(path).is_ok_and(|to| self.get(&to).is_some())
    }

    /// True when the agent has seen this file and it is no longer the same.
    pub(super) fn changed(&self, path: &str, found: &FileVersion) -> bool {
        if let Some(seen) = self.get(&real_name(path)) {
            return seen != *found;
        }
        dunce::canonicalize(path)
            .ok()
            .and_then(|to| Some(self.get(&to)? != FileVersion::of(&to)))
            .unwrap_or(false)
    }
}

/// `path` at this version and, if it is a link, the file it leads to.
fn with_target(path: &str, version: FileVersion) -> Vec<(PathBuf, FileVersion)> {
    let name = real_name(path);
    let target = dunce::canonicalize(path).ok().filter(|to| *to != name);
    let target = target.map(|to| (to.clone(), FileVersion::of(&to)));
    std::iter::once((name, version)).chain(target).collect()
}

/// `path` with the links in its folder followed, but not one in its last name.
fn real_name(path: &str) -> PathBuf {
    let path = Path::new(path);
    path.parent()
        .zip(path.file_name())
        .and_then(|(folder, name)| Some(dunce::canonicalize(folder).ok()?.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}

fn is_too_large(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|file| file.len() > MAX_FILE_BYTES)
}

impl ToolExecutor {
    /// Call before the steps of each model reply are judged or run.
    pub(crate) fn begin_reply(&self, reply: &str) {
        self.seen_files.begin_reply(reply);
    }

    /// Call before a tool opens the file it names.
    pub(super) fn look_at_file(&self, tool_name: &str, args: &Value) -> Option<Look> {
        let kind = match tool_name.to_ascii_lowercase().as_str() {
            "read" => LookKind::Read(Lines::of(args)),
            "edit" | "notebook_edit" => LookKind::Edit,
            _ => return None,
        };
        let input = args.get("file_path").or_else(|| args.get("path"))?;
        let path = resolve_tool_path(&self.cwd, input.as_str()?).ok()?;
        if is_too_large(&path) {
            return None;
        }
        let version = FileVersion::of(Path::new(&path));
        Some(Look {
            path,
            version,
            kind,
        })
    }

    /// Call when that tool is done.
    pub(super) fn remember_file(&self, look: Option<Look>, success: bool) {
        let Some(look) = look else { return };
        match look.kind {
            LookKind::Read(part) => {
                // A read that finds no file tells the agent it is gone.
                let gone = !Path::new(&look.path).exists();
                // Part of a file does not show what is in the rest.
                let whole = part.is_none_or(|lines| {
                    self.seen_files
                        .record_part(&look.path, &look.version, &lines)
                });
                if gone || (success && whole) {
                    self.seen_files.record_read(&look.path, look.version);
                }
            }
            LookKind::Edit if success => {
                let now = FileVersion::of(Path::new(&look.path));
                self.seen_files.record_edit(&look.path, &look.version, now);
            }
            LookKind::Edit => {}
        }
    }

    /// Why a whole-file write to `path` must wait until the agent has read the
    /// file it would replace.
    pub(super) fn unread_before_write(&self, path: &str, found: &FileVersion) -> Option<String> {
        let changed = self.changed_since_read(path, found);
        // A link that leads nowhere holds nothing to read. A file that cannot be
        // read as text was asked about instead.
        if changed.is_none()
            && (!Path::new(path).exists()
                || self.seen_files.knows(path)
                || crate::safety::private_files::cannot_be_shown(Path::new(path)))
        {
            return None;
        }
        if !found.is_known() {
            return Some(format!(
                "Nothing was written: {path} is not a file this account can read, so it is not replaced. Tell the person."
            ));
        }
        if is_too_large(path) {
            return Some(format!(
                "Nothing was written: {path} is larger than 10 MB, so it cannot be read in full and is not replaced as a whole. To change part of it, use the edit tool."
            ));
        }
        if changed.is_some() {
            return changed;
        }
        Some(format!(
            "Nothing was written: {path} already exists and you have not read all of it. Read the whole file first, in one call or in parts. Write it in your next reply, after you have seen the text: a read in the same reply as the write does not count. To change only part of it, use the edit tool."
        ))
    }

    /// The same for a proposed call, so that the person is not asked about a
    /// write that cannot run yet. A private file is left to the person instead,
    /// so that the agent never has to read old secrets to write new ones, and so
    /// is one that the agent cannot read as text.
    pub(crate) fn unread_before_call(&self, tool_name: &str, args: &Value) -> Option<String> {
        if tool_name.eq_ignore_ascii_case("notebook_edit") {
            return self.unread_notebook(args);
        }
        let asks = crate::safety::private_files::asks_to_replace;
        if !tool_name.eq_ignore_ascii_case("write")
            || asks(Path::new(&self.cwd), tool_name, args).is_some()
        {
            return None;
        }
        let input = args.get("file_path").or_else(|| args.get("path"))?;
        let path = resolve_tool_path(&self.cwd, input.as_str()?).ok()?;
        self.unread_before_write(&path, &FileVersion::of(Path::new(&path)))
    }

    /// The same for a notebook. A cell is named by its place or id, so its old
    /// text is not checked against what the agent expects, as the edit tool does.
    pub(super) fn unread_notebook(&self, args: &Value) -> Option<String> {
        let path = resolve_tool_path(&self.cwd, args.get("path")?.as_str()?.trim()).ok()?;
        let changed = self.changed_since_read(&path, &FileVersion::of(Path::new(&path)));
        let mode = args.get("edit_mode").or_else(|| args.get("editMode"));
        // A new cell replaces nothing. One too large to read can only be edited.
        if changed.is_some()
            || mode.and_then(Value::as_str) == Some("insert")
            || !Path::new(&path).exists()
            || self.seen_files.knows(&path)
            || is_too_large(&path)
        {
            return changed;
        }
        Some(format!(
            "Nothing was written: you have not read all of {path}. Read the whole notebook first. Change the cell in your next reply, after you have seen it: a read in the same reply does not count."
        ))
    }

    /// Why a write to `path` must wait until the agent has read it again.
    pub(super) fn changed_since_read(&self, path: &str, found: &FileVersion) -> Option<String> {
        if !self.seen_files.changed(path, found) {
            return None;
        }
        Some(format!(
            "Nothing was written: {path} changed since you last read it. Read the whole file again. In your next reply, after you have seen the new text, write it with those changes kept: a read in the same reply as the write does not count."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ToolResult;
    use crate::tools::background_tasks::BackgroundTaskAccess;
    use serde_json::json;
    use std::fs;

    struct Project {
        folder: tempfile::TempDir,
        agent: ToolExecutor,
    }

    impl Project {
        fn new(name: &str, text: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            fs::write(folder.path().join(name), text).unwrap();
            let agent = ToolExecutor::new(folder.path().to_str().unwrap());
            Self { folder, agent }
        }
        async fn run(&self, tool: &str, args: Value) -> ToolResult {
            self.agent.execute(tool, &args, None, "call").await
        }
        async fn read(&self, name: &str) -> ToolResult {
            self.run("read", json!({"file_path": name})).await
        }
        async fn write(&self, name: &str, text: &str) -> ToolResult {
            self.run("write", json!({"file_path": name, "content": text}))
                .await
        }
        fn person_saves(&self, name: &str, text: &str) {
            fs::write(self.folder.path().join(name), text).unwrap();
        }
        fn text(&self, name: &str) -> String {
            fs::read_to_string(self.folder.path().join(name)).unwrap()
        }
    }

    fn assert_refused(result: &ToolResult) {
        let error = result.error.as_deref().unwrap_or_default();
        assert!(!result.success, "the write went through");
        assert!(error.contains("changed since you last read it"), "{error}");
    }

    #[tokio::test]
    async fn a_write_waits_until_the_agent_has_read_the_persons_change() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.read("a.txt").await.success);
        project.person_saves("a.txt", "one\nmine\n");

        assert_refused(&project.write("a.txt", "two\n").await);
        assert_refused(&project.write("a.txt", "two\n").await);
        assert_eq!(project.text("a.txt"), "one\nmine\n");
        assert!(!project.folder.path().join("a.txt.bak").exists());

        // The read shows the change, although an older read is still stored.
        let again = project.read("a.txt").await;
        assert!(again.output.contains("mine"), "{}", again.output);
        assert!(project.write("a.txt", "two\nmine\n").await.success);
        assert_eq!(project.text("a.txt"), "two\nmine\n");
    }

    #[tokio::test]
    async fn a_change_between_two_messages_counts_only_in_that_conversation() {
        let conversation = |id: &str| {
            BackgroundTaskAccess::Scoped(BackgroundTaskScope {
                session_id: id.to_owned(),
                session_generation: "seen-files-test".to_owned(),
                owner: None,
                organization_id: None,
                workspace_id: None,
            })
        };
        let mut project = Project::new("a.txt", "one\n");
        let folder = project.folder.path().to_str().unwrap().to_owned();
        let message = |id| ToolExecutor::new(&folder).with_background_task_access(conversation(id));
        project.agent = message("first");
        assert!(project.read("a.txt").await.success);
        project.person_saves("a.txt", "one\nmine\n");

        project.agent = message("first");
        assert_refused(&project.write("a.txt", "two\n").await);
        assert_eq!(project.text("a.txt"), "one\nmine\n");
        project.agent = message("second");
        let unread = project.write("a.txt", "two\n").await;
        assert!(!unread.success);
        let reason = unread.error.unwrap_or_default();
        assert!(!reason.contains("changed since"), "{reason}");
    }

    #[tokio::test]
    async fn the_agents_own_changes_do_not_ask_for_another_read() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.write("new.txt", "1\n").await.success);
        assert!(project.write("new.txt", "2\n").await.success);

        assert!(project.read("a.txt").await.success);
        assert!(project.write("a.txt", "two\n").await.success);
        let edit = json!({"file_path": "a.txt", "old_string": "two", "new_string": "three"});
        assert!(project.run("edit", edit).await.success);
        assert!(project.write("a.txt", "four\n").await.success);

        project.person_saves("new.txt", "mine\n");
        assert_refused(&project.write("new.txt", "3\n").await);
    }

    #[tokio::test]
    async fn an_edit_keeps_the_persons_change_and_a_later_write_still_waits() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.read("a.txt").await.success);
        project.person_saves("a.txt", "one\nmine\n");

        let edit = json!({"file_path": "a.txt", "old_string": "one", "new_string": "two"});
        assert!(project.run("edit", edit).await.success);
        assert_eq!(project.text("a.txt"), "two\nmine\n");
        assert_refused(&project.write("a.txt", "three\n").await);
    }

    #[tokio::test]
    async fn reading_part_of_a_changed_file_is_not_enough() {
        let project = Project::new("a.txt", "one\ntwo\n");
        assert!(project.read("a.txt").await.success);
        project.person_saves("a.txt", "one\ntwo\nmine\n");
        let part = json!({"file_path": "a.txt", "offset": 1, "limit": 1});
        assert!(project.run("read", part).await.success);
        assert_refused(&project.write("a.txt", "three\n").await);
    }

    #[tokio::test]
    async fn a_file_the_agent_never_read_is_not_replaced() {
        let project = Project::new("a.txt", "one\ntwo\n");
        let refused = project.write("a.txt", "three\n").await;
        let error = refused.error.unwrap_or_default();
        assert!(error.contains("Read the whole file first"), "{error}");

        let part = json!({"file_path": "a.txt", "offset": 1, "limit": 1});
        assert!(project.run("read", part).await.success);
        assert!(!project.write("a.txt", "three\n").await.success);
        let edit = json!({"file_path": "a.txt", "old_string": "one", "new_string": "1"});
        assert!(project.run("edit", edit).await.success);
        assert!(!project.write("a.txt", "three\n").await.success);
        assert_eq!(project.text("a.txt"), "1\ntwo\n");

        assert!(project.read("a.txt").await.success);
        assert!(project.write("a.txt", "three\n").await.success);
    }

    #[tokio::test]
    async fn parts_count_as_the_whole_once_they_cover_one_version() {
        let project = Project::new("a.txt", "1\n2\n3\n4\n");
        let part = async |args: Value| {
            let mut args = args;
            args["file_path"] = json!("a.txt");
            assert!(project.run("read", args).await.success);
            project.write("a.txt", "new\n").await.success
        };
        assert!(!part(json!({"mode": "tail", "limit": 1})).await);
        assert!(!part(json!({"offset": 1, "limit": 1})).await);
        assert!(!part(json!({"offset": 3, "limit": 1})).await);
        // A new version starts over.
        project.person_saves("a.txt", "1\n2\n3\nmine\n");
        assert!(!part(json!({"offset": 2, "limit": 1})).await);
        assert!(!part(json!({"mode": "head", "limit": 1})).await);
        assert_eq!(project.text("a.txt"), "1\n2\n3\nmine\n");
        assert!(part(json!({"offset": 3, "limit": 50})).await);
        // What the agent wrote it knows, until someone else changes it.
        assert!(project.write("a.txt", "again\n").await.success);
        project.person_saves("a.txt", "mine\n");
        assert!(!project.write("a.txt", "third\n").await.success);
        assert_eq!(project.text("a.txt"), "mine\n");
        assert!(project.write("new.txt", "one\n").await.success);
        assert!(project.write("new.txt", "two\n").await.success);
    }

    #[tokio::test]
    async fn a_read_counts_only_for_the_replies_after_it() {
        let project = Project::new("a.txt", "one\n");
        project.agent.begin_reply("1");
        assert!(project.read("a.txt").await.success);
        assert!(!project.write("a.txt", "two\n").await.success);
        let edit = json!({"file_path": "a.txt", "old_string": "one", "new_string": "1"});
        assert!(project.run("edit", edit).await.success);
        assert!(!project.write("a.txt", "two\n").await.success);
        project.agent.begin_reply("2");
        assert!(project.write("a.txt", "two\n").await.success);
        // Its own text it knows at once.
        assert!(project.write("a.txt", "three\n").await.success);

        project.person_saves("a.txt", "mine\n");
        project.agent.begin_reply("3");
        assert!(project.read("a.txt").await.success);
        assert_refused(&project.write("a.txt", "four\n").await);
        assert_eq!(project.text("a.txt"), "mine\n");
        project.agent.begin_reply("4");
        assert!(project.write("a.txt", "four\n").await.success);
    }

    #[tokio::test]
    async fn text_in_a_picture_or_notebook_file_can_be_read_in_full() {
        let project = Project::new("a.svg", "<svg/>\n");
        fs::write(project.folder.path().join("b.ipynb"), "not a notebook\n").unwrap();
        for (name, text) in [("a.svg", "<svg/>"), ("b.ipynb", "not a notebook")] {
            assert!(!project.write(name, "new\n").await.success);
            let read = project.read(name).await;
            assert!(
                read.success && read.output.contains(text),
                "{}",
                read.output
            );
            assert!(project.write(name, "new\n").await.success);
        }
    }

    #[tokio::test]
    async fn a_file_too_large_to_read_is_not_replaced() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.read("a.txt").await.success);
        let path = project.folder.path().join("a.txt");
        let large = fs::OpenOptions::new().write(true).open(&path).unwrap();
        large.set_len(MAX_FILE_BYTES + 1).unwrap();
        let refused = project.write("a.txt", "two\n").await;
        let error = refused.error.unwrap_or_default();
        assert!(error.contains("larger than 10 MB"), "{error}");
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_FILE_BYTES + 1);
    }

    #[tokio::test]
    async fn a_reopened_conversation_reads_the_file_again() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.read("a.txt").await.success);
        let reopened = Project {
            agent: ToolExecutor::new(project.folder.path().to_str().unwrap()),
            folder: project.folder,
        };
        reopened.person_saves("a.txt", "mine\n");
        assert!(!reopened.write("a.txt", "two\n").await.success);
        assert_eq!(reopened.text("a.txt"), "mine\n");
    }

    #[tokio::test]
    async fn a_file_the_person_deleted_is_not_brought_back_unseen() {
        let project = Project::new("a.txt", "one\n");
        assert!(project.read("a.txt").await.success);
        fs::remove_file(project.folder.path().join("a.txt")).unwrap();
        assert_refused(&project.write("a.txt", "two\n").await);
        assert!(!project.folder.path().join("a.txt").exists());

        assert!(!project.read("a.txt").await.success);
        assert!(project.write("a.txt", "two\n").await.success);
    }

    #[tokio::test]
    async fn a_notebook_cell_is_replaced_only_when_read_or_unchanged() {
        let notebook = |source: &str| {
            json!({"cells": [{"cell_type": "code", "metadata": {}, "outputs": [],
                "execution_count": null, "source": [source]}],
                "metadata": {}, "nbformat": 4, "nbformat_minor": 5})
            .to_string()
        };
        let project = Project::new("a.ipynb", &notebook("one"));
        let cell = json!({"path": "a.ipynb", "cell_index": 0, "new_source": "two"});
        let refused = project.run("notebook_edit", cell.clone()).await;
        let error = refused.error.unwrap_or_default();
        assert!(error.contains("Read the whole notebook first"), "{error}");
        assert_eq!(project.text("a.ipynb"), notebook("one"));
        let proposed = project.agent.unread_before_call("notebook_edit", &cell);
        assert!(proposed.is_some(), "a person would be asked about it");
        let added = json!({"path": "a.ipynb", "edit_mode": "insert", "new_source": "new"});
        assert!(project.run("notebook_edit", added).await.success);
        project.person_saves("a.ipynb", &notebook("one"));

        assert!(project.read("a.ipynb").await.success);
        assert!(project.run("notebook_edit", cell.clone()).await.success);
        assert!(project.run("notebook_edit", cell.clone()).await.success);

        project.person_saves("a.ipynb", &notebook("mine"));
        assert_refused(&project.run("notebook_edit", cell.clone()).await);
        assert_eq!(project.text("a.ipynb"), notebook("mine"));
        assert!(project.read("a.ipynb").await.success);
        assert!(project.run("notebook_edit", cell).await.success);
    }

    #[tokio::test]
    async fn only_deleting_a_notebook_cell_needs_no_text() {
        let cell = |text: &str| json!({"cell_type": "code", "source": [text]});
        let before = json!({"cells": [cell("one"), cell("two")]}).to_string();
        let project = Project::new("a.ipynb", &before);
        assert!(project.read("a.ipynb").await.success);
        for mode in ["replace", "insert"] {
            let args = json!({"path": "a.ipynb", "cell_index": 0, "edit_mode": mode});
            let refused = project.run("notebook_edit", args).await;
            let error = refused.error.unwrap_or_default();
            assert!(error.contains("new_source is missing"), "{error}");
            assert_eq!(project.text("a.ipynb"), before);
        }

        let args = json!({"path": "a.ipynb", "cell_index": 0, "edit_mode": "delete"});
        let missing = project.agent.missing_required("notebook_edit", &args);
        assert!(missing.is_empty(), "{missing:?}");
        let deleted = project.run("notebook_edit", args).await;
        assert!(deleted.success, "{deleted:?}");
        let after: Value = serde_json::from_str(&project.text("a.ipynb")).unwrap();
        assert_eq!(after, json!({"cells": [cell("two")]}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_read_through_a_link_is_the_same_file() {
        let project = Project::new("a.txt", "one\n");
        std::os::unix::fs::symlink("a.txt", project.folder.path().join("link.txt")).unwrap();
        assert!(project.read("link.txt").await.success);
        project.person_saves("a.txt", "mine\n");
        assert_refused(&project.write("a.txt", "two\n").await);
        assert_eq!(project.text("a.txt"), "mine\n");
    }
}
