//! What a `write` would replace, for the person deciding whether to allow it.

use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Value, json};

use crate::safety::ActionFirewall;
use crate::sandbox::FileVersion;

/// Larger files are reported without their text.
const MAX_TEXT_BYTES: u64 = 64 * 1024;

/// `{exists, text?}` for the file a `write` with `args` targets, resolved as
/// the write resolves it. `None` when that cannot be told. The text is left
/// out when it is large, not text, or in a file a read would have to ask about.
pub async fn current_file(cwd: &str, args: &Value) -> Option<Value> {
    let input = args.get("file_path").or_else(|| args.get("path"))?;
    let path = super::registry::resolve_tool_path(cwd, input.as_str()?).ok()?;
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(json!({"exists": false})),
        Err(_) => return None,
    };
    if !metadata.is_file() {
        return None;
    }
    let mut current = json!({"exists": true});
    let readable = |path: &Path| {
        ActionFirewall::new(cwd)
            .check_file_read(&path.to_string_lossy())
            .is_allowed()
    };
    // A link's own name can hide where it leads.
    let target = tokio::fs::canonicalize(&path).await.ok()?;
    if metadata.len() <= MAX_TEXT_BYTES && readable(Path::new(&path)) && readable(&target) {
        if let Ok(text) = tokio::fs::read_to_string(&target).await {
            if !text.contains('\0') {
                current["text"] = Value::String(text);
            }
        }
    }
    Some(current)
}

/// The version of that file, to hold an answer to what the person was shown.
pub async fn file_version(cwd: &str, args: &Value) -> Option<FileVersion> {
    let input = args.get("file_path").or_else(|| args.get("path"))?;
    let path = super::registry::resolve_tool_path(cwd, input.as_str()?).ok()?;
    tokio::task::spawn_blocking(move || FileVersion::of(Path::new(&path)))
        .await
        // Compares as unknown, which no write runs over.
        .unwrap_or_else(|_| FileVersion::unknown())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tells_a_new_file_from_one_that_would_be_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let cwd = folder.path().to_str().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            std::fs::write(folder.path().join(name), bytes).unwrap();
        };
        write("notes.txt", b"old\n");
        write("empty.txt", b"");
        write(".env", b"KEY=secret");
        write("binary", b"a\0b");
        write("latin1", &[0xe9]);
        write("large", &vec![b'a'; MAX_TEXT_BYTES as usize + 1]);
        std::fs::create_dir(folder.path().join("folder")).unwrap();

        let exists = json!({"exists": true});
        for (args, expected) in [
            (json!({"path": "new.txt"}), Some(json!({"exists": false}))),
            (
                json!({"path": "no/such/new.txt"}),
                Some(json!({"exists": false})),
            ),
            (
                json!({"path": "notes.txt"}),
                Some(json!({"exists": true, "text": "old\n"})),
            ),
            (
                json!({"file_path": folder.path().join("notes.txt")}),
                Some(json!({"exists": true, "text": "old\n"})),
            ),
            (
                json!({"path": "empty.txt"}),
                Some(json!({"exists": true, "text": ""})),
            ),
            (json!({"path": ".env"}), Some(exists.clone())),
            (json!({"path": "binary"}), Some(exists.clone())),
            (json!({"path": "latin1"}), Some(exists.clone())),
            (json!({"path": "large"}), Some(exists.clone())),
            (json!({"path": "folder"}), None),
            (json!({"path": "notes.txt/below"}), None),
            (json!({"path": " "}), None),
            (json!({"path": 1}), None),
            (json!({}), None),
        ] {
            assert_eq!(current_file(cwd, &args).await, expected, "{args}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_to_a_sensitive_file_does_not_show_its_text() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(".env"), "KEY=secret").unwrap();
        std::os::unix::fs::symlink(folder.path().join(".env"), folder.path().join("notes.txt"))
            .unwrap();
        assert_eq!(
            current_file(
                folder.path().to_str().unwrap(),
                &json!({"path": "notes.txt"})
            )
            .await,
            Some(json!({"exists": true}))
        );
    }
}
