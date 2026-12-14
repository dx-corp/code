//! Which stored result of this thread a mistyped `ref` names.
//!
//! A stored output's ref pins two ids (`<object>@<version>`). A model copying
//! one sometimes keeps one id and drops or rewrites the rest; production
//! 2026-12-13 read `vfs-object-<version uuid>` for
//! `vfs-object-<object uuid>@vfs-version-<version uuid>` twice in one day.
//! Each such ref still names exactly one result this thread stored, by an id
//! only that result carries.

use super::{Context, Message};
use crate::event::{Output, PrincipalId};

/// The fewest hex digits an id must carry to identify a stored result alone:
/// a UUID's 32.
const MIN_ID_HEX_DIGITS: usize = 32;

/// The UUID-sized ids in `reference`: runs of hex digits and dashes holding
/// at least [`MIN_ID_HEX_DIGITS`] hex digits, without their outer dashes.
fn ids(reference: &str) -> Vec<&str> {
    reference
        .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .map(|run| run.trim_matches('-'))
        .filter(|run| run.chars().filter(char::is_ascii_hexdigit).count() >= MIN_ID_HEX_DIGITS)
        .collect()
}

impl Context {
    /// The stored output ref `sent` names when it is not one itself: the one
    /// ref, among the outputs of `principal`'s calls this context retains,
    /// that carries every UUID-sized id in `sent`. `None` when `sent` is a
    /// stored ref already, carries no such id, or names none or several.
    pub fn stored_output_named(&self, sent: &str, principal: &PrincipalId) -> Option<String> {
        let sent = sent.trim();
        let wanted = ids(sent);
        if wanted.is_empty() {
            return None;
        }
        let evidence = self
            .tool_evidence
            .iter()
            .map(|evidence| (&evidence.result.output, &evidence.call.principal));
        let history = self
            .history
            .iter()
            .filter_map(|entry| match &entry.message {
                Message::Tool { call, output, .. } => self
                    .proposed_call(call)
                    .map(|proposed| (output, &proposed.principal)),
                _ => None,
            });
        let mut stored: Vec<&str> = Vec::new();
        for (output, owner) in evidence.chain(history) {
            if let Output::Ref(reference) = output
                && owner == principal
                && !stored.contains(&reference.as_str())
            {
                stored.push(reference.as_str());
            }
        }
        if stored.contains(&sent) {
            return None;
        }
        let mut named = stored
            .into_iter()
            .filter(|reference| wanted.iter().all(|id| reference.contains(id)));
        let first = named.next()?;
        named.next().is_none().then(|| first.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::ids;

    #[test]
    fn ids_are_the_uuid_sized_runs_without_their_prefix() {
        assert_eq!(
            ids("vfs-object-01a26d1d-a44c-7b11-b67d-0dcf77751df2"),
            ["01a26d1d-a44c-7b11-b67d-0dcf77751df2"]
        );
        assert_eq!(
            ids(
                "vfs-object-01a26d1d-a44c-7b11-b67d-0dbf133e6683@vfs-version-01a26d1d-a44c-7b11-b67d-0dcf77751df2"
            ),
            [
                "01a26d1d-a44c-7b11-b67d-0dbf133e6683",
                "01a26d1d-a44c-7b11-b67d-0dcf77751df2"
            ]
        );
        assert!(ids("home-work:workspace").is_empty());
        assert!(ids("result-1@v1").is_empty());
    }
}
