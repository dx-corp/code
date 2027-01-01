//! Which version of each file the agent last saw, so that a write never
//! replaces a change it does not know about.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use super::{ToolExecutor, resolve_tool_path};
use crate::sandbox::FileVersion;
use crate::tools::background_tasks::BackgroundTaskScope;

/// Files above this size are not followed: each look reads the whole file.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Conversations followed at once. The one used longest ago is forgotten first.
const MAX_CONVERSATIONS: usize = 256;

/// Each message gets its own executor, so what a conversation has seen is kept here.
static CONVERSATIONS: Mutex<Vec<(BackgroundTaskScope, Arc<SeenFiles>)>> = Mutex::new(Vec::new());

#[derive(Default)]
pub(super) struct SeenFiles(Mutex<HashMap<PathBuf, FileVersion>>);

/// A file as it was just before a tool opened it.
pub(super) struct Look {
    path: String,
    version: FileVersion,
    kind: LookKind,
}

enum LookKind {
    Read {
        whole: bool,
    },
    /// Changes part of a file and keeps the rest as it finds it.
    Edit,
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
        let seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.get(path).cloned()
    }

    /// Remembers `version` for `path`, and for the file it leads to if it is a link.
    pub(super) fn record(&self, path: &str, version: FileVersion) {
        let name = real_name(path);
        let target = dunce::canonicalize(path).ok().filter(|to| *to != name);
        let target = target.map(|to| (FileVersion::of(&to), to));
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.insert(name, version);
        if let Some((version, to)) = target {
            seen.insert(to, version);
        }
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

/// `path` with the links in its folder followed, but not one in its last name.
fn real_name(path: &str) -> PathBuf {
    let path = Path::new(path);
    path.parent()
        .zip(path.file_name())
        .and_then(|(folder, name)| Some(dunce::canonicalize(folder).ok()?.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}

fn reads_whole_file(args: &Value) -> bool {
    let mode = args.get("mode").and_then(Value::as_str);
    args.get("offset").is_none()
        && args.get("limit").is_none()
        && mode.is_none_or(|mode| mode == "normal")
}

impl ToolExecutor {
    /// Call before a tool opens the file it names.
    pub(super) fn look_at_file(&self, tool_name: &str, args: &Value) -> Option<Look> {
        let kind = match tool_name.to_ascii_lowercase().as_str() {
            "read" => LookKind::Read {
                whole: reads_whole_file(args),
            },
            "edit" | "notebook_edit" => LookKind::Edit,
            _ => return None,
        };
        let input = args.get("file_path").or_else(|| args.get("path"))?;
        let path = resolve_tool_path(&self.cwd, input.as_str()?).ok()?;
        if std::fs::metadata(&path).is_ok_and(|file| file.len() > MAX_FILE_BYTES) {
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
            LookKind::Read { whole } => {
                // A read that finds no file tells the agent it is gone.
                let told = success || !Path::new(&look.path).exists();
                // Part of a file does not show what changed in the rest.
                if told && (whole || !self.seen_files.changed(&look.path, &look.version)) {
                    self.seen_files.record(&look.path, look.version);
                }
            }
            LookKind::Edit => {
                let known = self.seen_files.get(&real_name(&look.path));
                // After someone else's change the agent still has to read it.
                if success && known.is_some_and(|known| known == look.version) {
                    let now = FileVersion::of(Path::new(&look.path));
                    self.seen_files.record(&look.path, now);
                }
            }
        }
    }

    pub(super) fn notebook_changed_since_read(&self, path: &str) -> Option<String> {
        self.changed_since_read(path, &FileVersion::of(Path::new(path)))
    }

    /// Why a write to `path` must wait until the agent has read it again.
    pub(super) fn changed_since_read(&self, path: &str, found: &FileVersion) -> Option<String> {
        if !self.seen_files.changed(path, found) {
            return None;
        }
        Some(format!(
            "Nothing was written: {path} changed since you last read it. Read the whole file again, without offset or limit, keep the new changes, then write it again."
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
        assert!(project.write("a.txt", "two\n").await.success);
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
    async fn a_notebook_cell_the_person_changed_is_kept() {
        let notebook = |source: &str| {
            json!({"cells": [{"cell_type": "code", "metadata": {}, "outputs": [],
                "execution_count": null, "source": [source]}],
                "metadata": {}, "nbformat": 4, "nbformat_minor": 5})
            .to_string()
        };
        let project = Project::new("a.ipynb", &notebook("one"));
        let cell = json!({"path": "a.ipynb", "cell_index": 0, "new_source": "two"});
        assert!(project.read("a.ipynb").await.success);
        assert!(project.run("notebook_edit", cell.clone()).await.success);
        assert!(project.run("notebook_edit", cell.clone()).await.success);

        project.person_saves("a.ipynb", &notebook("mine"));
        assert_refused(&project.run("notebook_edit", cell.clone()).await);
        assert_eq!(project.text("a.ipynb"), notebook("mine"));
        assert!(project.read("a.ipynb").await.success);
        assert!(project.run("notebook_edit", cell).await.success);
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
