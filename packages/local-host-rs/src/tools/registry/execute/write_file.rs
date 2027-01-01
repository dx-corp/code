//! The `write` tool.

use super::*;
use crate::sandbox::FileVersion;

impl ToolExecutor {
    /// Writes `content` to one file, over the version found when this starts.
    /// `approved_file` is the version the person was shown, when they were asked.
    pub(super) async fn write_file(
        &self,
        args: &Value,
        cancel: Option<&CancellationToken>,
        approved_file: Option<FileVersion>,
    ) -> ToolResult {
        let start_time = Instant::now();
        let raw_path = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let path = match resolve_tool_path(&self.cwd, raw_path) {
            Ok(resolved) => resolved,
            Err(message) => return ToolResult::failure(message),
        };

        if let Some(err) = self.deny_native_write_outside_sandbox(&path) {
            return err;
        }

        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let preview_diff = args
            .get("previewDiff")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let backup = args
            .get("backup")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);

        let target = std::path::Path::new(&path);
        let found = crate::sandbox::FileVersion::of(target);
        // The person answered for the file as it was shown to them.
        if approved_file.is_some_and(|shown| shown != found || !shown.is_known()) {
            return changed_file_result(&path, start_time);
        }

        let file_existed = target.exists();
        let mut previous_content: Option<String> = None;
        if file_existed {
            if let Ok(text) = tokio::fs::read_to_string(&path).await {
                previous_content = Some(text);
            }
        }

        if !begin_mutation_commit(cancel).await {
            return cancelled_tool_result("write cancelled");
        }

        // Backup and directory creation must not use path-based
        // `create_dir_all` / `rename` / `write` before the pinned
        // `commit_native_write`: a background process can swap an
        // ancestor for a symlink after the preflight and those side
        // effects would mutate outside the writable roots even if
        // the later commit rejects the final write (review finding
        // on #3144). Route the backup through the same atomic
        // check-and-write API; parent creation is handled inside it.
        let mut backup_path: Option<String> = None;
        if file_existed && backup {
            if let Some(prev) = &previous_content {
                let backup_target = format!("{path}.bak");
                match crate::sandbox::commit_native_write(
                    self.sandbox_policy.as_ref(),
                    std::path::Path::new(&self.cwd),
                    std::path::Path::new(&backup_target),
                    prev.as_bytes(),
                ) {
                    Ok(()) => backup_path = Some(backup_target),
                    Err(error) => report_diagnostic_nonblocking(format!(
                        "[write] failed to write backup {backup_target}: {error}"
                    )),
                }
            }
        }

        // Atomic check-and-write: revalidates the policy against the
        // directory the bytes actually land in (see
        // `sandbox::commit_native_write`), closing the
        // check-then-write symlink-swap race.
        let write_result = crate::sandbox::commit_native_write_over(
            self.sandbox_policy.as_ref(),
            std::path::Path::new(&self.cwd),
            target,
            content.as_bytes(),
            &found,
        );

        // A write that fails leaves the file as it was, so there is
        // nothing to put back.
        match write_result {
            Ok(()) => {}
            Err(crate::sandbox::NativeWriteError::Changed) => {
                return changed_file_result(&path, start_time);
            }
            Err(error) => {
                let details = WriteDetails::new(path.clone())
                    .with_duration(start_time.elapsed().as_millis() as u64);
                return ToolResult::failure(error.to_string()).with_details(details.to_json());
            }
        }
        let written = crate::sandbox::FileVersion::of(target);

        let diff = if preview_diff {
            previous_content.as_ref().map(|old| {
                let diff = similar::TextDiff::from_lines(old, &content);
                diff.unified_diff().to_string()
            })
        } else {
            None
        };

        let display_path = if raw_path.is_empty() { &path } else { raw_path };
        let mut linter_output = String::new();
        let lsp_diagnostics = if self.may_launch_native_language_server() {
            match lsp::collect_diagnostics_for_paths(&self.cwd, std::slice::from_ref(&path)).await {
                Ok(map) => {
                    if let Some(file_diags) = map.get(&path).or_else(|| map.get(display_path)) {
                        linter_output =
                            lsp::format_lsp_summary(display_path, file_diags.as_slice());
                    }
                    Some(map)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let validators = if self.ambient_mutation_validators_enabled {
            match run_validators_with_diagnostics(
                std::slice::from_ref(&path),
                lsp_diagnostics.as_ref(),
            )
            .await
            {
                Ok(results) => Some(results),
                Err(err) => {
                    if let Some(prev) = &previous_content {
                        if let Err(error) = crate::sandbox::commit_native_write_over(
                            self.sandbox_policy.as_ref(),
                            std::path::Path::new(&self.cwd),
                            target,
                            prev.as_bytes(),
                            &written,
                        ) {
                            report_diagnostic_nonblocking(format!(
                                "[write] failed to restore original content of {path}: {error}"
                            ));
                        }
                    }
                    return ToolResult::failure(err);
                }
            }
        } else {
            None
        };

        self.invalidate_file_cache(&path);

        let mut details = WriteDetails::new(path.clone())
            .with_bytes(content.len() as u64)
            .with_created(!file_existed)
            .with_duration(start_time.elapsed().as_millis() as u64);
        if let Some(diff) = diff {
            details = details.with_diff(diff);
        }
        if let Some(backup_path) = backup_path {
            details = details.with_backup(backup_path);
        }
        if let Some(validators) = validators {
            details = details.with_validators(validators);
        }

        let mut summary = format!("File written successfully: {path}");
        if !linter_output.is_empty() {
            summary.push_str(&linter_output);
        }

        ToolResult::success(summary).with_details(details.to_json())
    }
}

/// Nothing was written: the file is not the one this write was made for.
fn changed_file_result(path: &str, started: Instant) -> ToolResult {
    let details =
        WriteDetails::new(path.to_owned()).with_duration(started.elapsed().as_millis() as u64);
    ToolResult::failure(format!(
        "Nothing was written: {path} changed after this write was proposed. Read the file again, keep the new changes, then propose the write again."
    ))
    .with_details(details.to_json())
}
