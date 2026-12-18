//! A surface-ready description of the change an action confirmation asks
//! about. It is built once, where the question binds to its proposed call,
//! and carried on the `ActionConfirmation` so every surface — the app's
//! request card and the Slack card — renders the same request.
//!
//! Everything in it comes from declarations: the action's catalog risk
//! classification and reversal metadata, its declared description, and the
//! exact proposed arguments. Nothing is read back from an action's name.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ToolSpec;

/// Catalog-declared facts about one action, answered by the `Tools` port's
/// `action_surface` and filled from the connector catalog
/// (`ConnectorActionSurface` in dex-core). `None` means the action declares
/// no connector surface; the request then describes the tool from its label
/// alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSurface {
    /// The provider's display name, e.g. `GitHub`.
    #[serde(default)]
    pub system: String,
    /// The provider's catalog id, e.g. `github`; a surface's logo key.
    #[serde(default)]
    pub system_id: String,
    /// The catalog action id; also a request's grouping key.
    #[serde(default)]
    pub action_id: String,
    /// The declared sentence naming what the action does.
    #[serde(default)]
    pub description: String,
    /// One of `read`, `write`, `delete`.
    #[serde(default)]
    pub effect: String,
    /// The declaration marks a risky change; this does not prove irreversibility.
    #[serde(default)]
    pub destructive: bool,
    /// The action id the catalog declares puts this change back.
    #[serde(default)]
    pub reversible_by: Option<String>,
    /// The declared description of that inverse action.
    #[serde(default)]
    pub reversible_label: Option<String>,
    /// The change names an external recipient or destination.
    #[serde(default)]
    pub external_destination: bool,
    /// Verb phrase that stands the change back up as a fresh action when no
    /// inverse exists, e.g. "invite {subject} back".
    #[serde(default)]
    pub reissue: Option<String>,
    /// The honest cost of that reissue, e.g. "they would have to accept".
    #[serde(default)]
    pub reissue_caveat: Option<String>,
    /// The input pointers that name the record this action changes, from its
    /// governed `[target]` spec. The last one is the record itself.
    #[serde(default)]
    pub subject_pointers: Vec<String>,
}

/// How a change can be put back, derived from declarations only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionReversal {
    /// No way back is declared, so permanence is unknown.
    #[default]
    Undeclared,
    /// The catalog names the action that puts this change back.
    DeclaredInverse {
        /// The inverse's action id.
        action: String,
        /// The inverse's declared description, for the card's reversal line.
        label: String,
    },
    /// No inverse puts it back, but the change can be stood back up by a
    /// fresh action, e.g. "invite Sam back, but they would have to accept".
    Reissue {
        /// The full reversal clause a surface states after "You can".
        label: String,
    },
    /// An explicit declaration says nobody can put it back.
    Irreversible,
    /// Sent to an external destination: cannot be taken back once delivered.
    Sent,
}

/// The request a confirmation card shows: what the change is, why now, what
/// it changes and whether it can be put back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRequest {
    /// Plain-words title with the action's own verb, e.g.
    /// `Remove Sam from GitHub`; falls back to the declared noun when the
    /// record is not named.
    #[serde(default)]
    pub title: String,
    /// The verb a decision button uses, e.g. `Remove`.
    #[serde(default)]
    pub verb: String,
    /// The record the change acts on, e.g. `Sam`; empty when undeclared.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject: String,
    /// The system the change is in, e.g. `GitHub`; empty when undeclared.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system: String,
    /// The system's catalog id, e.g. `github`; a surface's logo key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_id: String,
    /// The declared kind of change, subject-free, e.g. `Remove GitHub
    /// member`; a grouped card's shared title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// Why the change is asked about now.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// What changes: the exact proposed arguments, one line each, bounded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<String>,
    /// How to reverse the change, or what is known when no undo is declared.
    #[serde(default)]
    pub reversal: ActionReversal,
    /// Requests sharing this key are the same kind of change on the same
    /// system; surfaces group them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group_key: String,
}

const MAX_CHANGE_LINES: usize = 12;
const MAX_CHANGE_LINE: usize = 160;
const MAX_TITLE: usize = 96;

/// Verbs keep a trailing particle: "Turn off", "Sign out", "Put back".
const PARTICLES: [&str; 6] = ["on", "off", "out", "up", "down", "back"];

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The declared sentence minus its how clause ("by exact organization and
/// login", "using a fresh state digest") and its first article, which leaves
/// the verb phrase: "Remove GitHub member".
fn verb_phrase(description: &str) -> String {
    let sentence = description.trim().trim_end_matches('.');
    let phrase = [" by ", " using ", " with a ", " with an ", " with the "]
        .iter()
        .find_map(|cut| sentence.find(cut).map(|at| &sentence[..at]))
        .unwrap_or(sentence);
    let mut words = phrase.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut rest = words.collect::<Vec<_>>().join(" ");
    for article in ["one ", "a ", "an ", "the "] {
        if rest
            .get(..article.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(article))
        {
            rest = rest[article.len()..].to_owned();
            break;
        }
    }
    let title = if rest.is_empty() {
        first.to_owned()
    } else {
        format!("{first} {rest}")
    };
    truncate(title.trim_end_matches('.'), MAX_TITLE)
}

/// The button's verb: the leading imperative word, keeping a particle
/// ("Turn off", "Sign out").
fn verb(phrase: &str) -> String {
    let mut words = phrase.split_whitespace();
    let Some(first) = words.next() else {
        return "Approve".to_owned();
    };
    match words.next() {
        Some(particle) if PARTICLES.contains(&particle.to_lowercase().as_str()) => {
            format!("{first} {particle}")
        }
        _ => first.to_owned(),
    }
}

/// Capitalize the first character of a display word: "sam" reads "Sam".
fn title_word(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => format!(
            "{}{}",
            first.to_uppercase().collect::<String>(),
            chars.as_str()
        ),
        None => String::new(),
    }
}

/// The record the change acts on: the last declared target pointer's arg
/// value, e.g. `/username` -> the `username` argument's value "Sam".
fn subject(args: &Value, subject_pointers: &[String]) -> String {
    let Some(object) = args.as_object() else {
        return String::new();
    };
    let Some(pointer) = subject_pointers.last() else {
        return String::new();
    };
    let key = pointer.rsplit('/').next().unwrap_or_default();
    let value = object.get(key).map(short_value).unwrap_or_default();
    if value.is_empty() {
        return String::new();
    }
    title_word(&truncate(&value, 40))
}

/// A JSON pointer's last segment names the argument it points at.
fn pointer_key(pointer: &str) -> &str {
    pointer.rsplit('/').next().unwrap_or(pointer)
}

/// Words a description's how clause gives to its identifying fields, e.g.
/// "by exact organization and login" -> `organization`, `login`. Used to
/// name the target-pointer arguments in words when the counts line up.
fn field_words(description: &str, subject_pointers: &[String]) -> Vec<String> {
    let Some(at) = [" by ", " using "]
        .iter()
        .filter_map(|cut| description.find(cut).map(|at| (at, cut.len())))
        .next()
    else {
        return Vec::new();
    };
    let clause = description[at.0 + at.1..]
        .split('.')
        .next()
        .unwrap_or("")
        .to_lowercase();
    const STOP: [&str; 8] = ["exact", "and", "the", "a", "an", "of", "for", "its"];
    let words: Vec<String> = clause
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !STOP.contains(word))
        .map(str::to_owned)
        .collect();
    if words.len() == subject_pointers.len() {
        words
    } else {
        Vec::new()
    }
}

/// One line per top-level argument, bounded: facts in words ("Deixic
/// organization", "GitHub member sam") from declared field names, never a
/// raw `key: value` dump. `confirmation` is binding plumbing, not a change.
fn change_lines(
    args: &Value,
    surface: Option<&ActionSurface>,
    subject_key: &str,
    subject_noun: &str,
) -> Vec<String> {
    let Some(object) = args.as_object() else {
        return Vec::new();
    };
    let (system, fields) = match surface {
        Some(surface) => (
            surface.system.as_str(),
            field_words(&surface.description, &surface.subject_pointers),
        ),
        None => ("", Vec::new()),
    };
    let word_for = |key: &str| -> String {
        if let Some(surface) = surface
            && let Some(at) = surface
                .subject_pointers
                .iter()
                .position(|pointer| pointer_key(pointer) == key)
            && let Some(word) = fields.get(at)
        {
            return word.clone();
        }
        key.replace('_', " ")
    };
    let entries: Vec<(&String, &Value)> = object
        .iter()
        .filter(|(key, _)| *key != "confirmation")
        .collect();
    let mut lines = Vec::new();
    for (shown, (key, value)) in entries.iter().enumerate() {
        if lines.len() >= MAX_CHANGE_LINES {
            let rest = entries.len() - shown;
            lines.push(format!("and {rest} more"));
            break;
        }
        let value = match value {
            Value::Array(items) => {
                let shown: Vec<String> = items
                    .iter()
                    .take(5)
                    .map(|item| truncate(&short_value(item), 24))
                    .collect();
                if items.len() > shown.len() {
                    format!("{} (+{} more)", shown.join(", "), items.len() - shown.len())
                } else {
                    shown.join(", ")
                }
            }
            other => truncate(&short_value(other), MAX_CHANGE_LINE),
        };
        if value.is_empty() {
            continue;
        }
        let line = if key.as_str() == subject_key && !subject_noun.is_empty() {
            match system.is_empty() {
                true => format!("{subject_noun} {value}"),
                false => format!("{system} {subject_noun} {value}"),
            }
        } else if entries[shown].1.is_object() {
            format!("{key}: {value}")
        } else {
            format!("{} {}", title_word(&value), word_for(key.as_str()))
        };
        lines.push(truncate(&line, MAX_CHANGE_LINE));
    }
    lines
}

fn short_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The verb's preposition toward its system: "Remove Sam from GitHub".
fn preposition(verb: &str) -> &'static str {
    match verb.to_lowercase().as_str() {
        "remove" | "delete" | "revoke" | "kick" | "drop" | "detach" | "unshare" | "withdraw" => {
            "from"
        }
        "invite" | "add" | "send" | "grant" | "assign" | "transfer" => "to",
        "disable" | "suspend" | "archive" | "rotate" | "demote" => "in",
        _ => "in",
    }
}

/// The request a confirmation for `spec`'s call with `args` shows. `question`
/// is the reason the person is being asked, already produced by the policy or
/// the ask.
pub fn build(
    spec: &ToolSpec,
    surface: Option<&ActionSurface>,
    args: &Value,
    question: &str,
) -> ActionRequest {
    let subject = surface
        .map(|surface| subject(args, &surface.subject_pointers))
        .unwrap_or_default();
    let (title, system, reversal, group_key) = match surface {
        Some(surface) => {
            let phrase = verb_phrase(&surface.description);
            let verb = verb(&phrase);
            let title = if subject.is_empty() || phrase.is_empty() {
                phrase.clone()
            } else if surface.system.is_empty() {
                format!("{verb} {subject}")
            } else {
                format!("{verb} {subject} {} {}", preposition(&verb), surface.system)
            };
            let reversal = if let (Some(action), Some(label)) =
                (&surface.reversible_by, &surface.reversible_label)
            {
                ActionReversal::DeclaredInverse {
                    action: action.clone(),
                    label: label.clone(),
                }
            } else if let Some(phrase) = &surface.reissue {
                let who = if subject.is_empty() {
                    "it".to_owned()
                } else {
                    subject.clone()
                };
                let mut label = phrase.replace("{subject}", &who);
                if let Some(caveat) = &surface.reissue_caveat {
                    label = format!("{label}, but {caveat}");
                }
                ActionReversal::Reissue { label }
            } else if surface.external_destination {
                ActionReversal::Sent
            } else {
                ActionReversal::Undeclared
            };
            (
                title,
                surface.system.clone(),
                reversal,
                surface.action_id.clone(),
            )
        }
        None => (
            spec.label.clone(),
            String::new(),
            ActionReversal::Undeclared,
            spec.name.as_str().to_owned(),
        ),
    };
    let title = if title.is_empty() {
        spec.label.clone()
    } else {
        title
    };
    let subject_noun = surface
        .map(|surface| {
            let phrase = verb_phrase(&surface.description);
            let rest = phrase.split_whitespace().skip(1).collect::<Vec<_>>();
            rest.last().map(|word| word.to_string()).unwrap_or_default()
        })
        .unwrap_or_default();
    let subject_key = surface
        .and_then(|surface| surface.subject_pointers.last())
        .map(|pointer| pointer_key(pointer).to_owned())
        .unwrap_or_default();
    ActionRequest {
        verb: verb(&title),
        title,
        subject,
        system,
        system_id: surface
            .map(|surface| surface.system_id.clone())
            .unwrap_or_default(),
        kind: surface
            .map(|surface| verb_phrase(&surface.description))
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| spec.label.clone()),
        question: question.to_owned(),
        changes: change_lines(args, surface, &subject_key, &subject_noun),
        reversal,
        group_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str, label: &str) -> ToolSpec {
        ToolSpec {
            name: crate::ToolName::new(name),
            label: label.to_owned(),
            description: String::new(),
            schema: json!({}),
            read_only: false,
            core: false,
            governance: crate::GovernanceClass::Guardian,
            executor: crate::ExecutorKind::InProcess,
        }
    }

    fn surface() -> ActionSurface {
        ActionSurface {
            system: "GitHub".into(),
            system_id: "github".into(),
            action_id: "github.org.member.remove".into(),
            description: "Remove one GitHub member by exact organization and login".into(),
            effect: "delete".into(),
            destructive: true,
            reversible_by: None,
            reversible_label: None,
            external_destination: false,
            reissue: Some("invite {subject} back".into()),
            reissue_caveat: Some("they would have to accept".into()),
            subject_pointers: vec!["/org".into(), "/username".into()],
        }
    }

    #[test]
    fn declared_description_drives_title_verb_and_group() {
        let request = build(
            &spec("github.write", "Write to GitHub"),
            Some(&surface()),
            &json!({"org": "deixic", "username": "sam"}),
            "Sam's last day was Friday.",
        );
        assert_eq!(request.title, "Remove Sam from GitHub");
        assert_eq!(request.verb, "Remove");
        assert_eq!(request.subject, "Sam");
        assert_eq!(request.system, "GitHub");
        assert_eq!(request.system_id, "github");
        assert_eq!(
            request.reversal,
            ActionReversal::Reissue {
                label: "invite Sam back, but they would have to accept".into(),
            }
        );
        assert_eq!(request.group_key, "github.org.member.remove");
        assert_eq!(
            request.changes,
            vec![
                "Deixic organization".to_owned(),
                "GitHub member sam".to_owned()
            ]
        );
    }

    #[test]
    fn unnamed_subject_falls_back_to_the_declared_noun() {
        let request = build(
            &spec("github.write", "Write to GitHub"),
            Some(&surface()),
            &json!({"org": "deixic"}),
            "why",
        );
        assert_eq!(request.title, "Remove GitHub member");
        assert_eq!(request.subject, "");
        assert_eq!(
            request.reversal,
            ActionReversal::Reissue {
                label: "invite it back, but they would have to accept".into(),
            }
        );
    }

    #[test]
    fn declared_inverse_beats_a_reissue_phrase() {
        let mut surface = surface();
        surface.reversible_by = Some("github.org.member.invite".into());
        surface.reversible_label = Some("Invite GitHub organization member".into());
        let request = build(
            &spec("github.write", "Write to GitHub"),
            Some(&surface),
            &json!({"org": "deixic", "username": "sam"}),
            "why",
        );
        assert_eq!(
            request.reversal,
            ActionReversal::DeclaredInverse {
                action: "github.org.member.invite".into(),
                label: "Invite GitHub organization member".into(),
            }
        );
    }

    #[test]
    fn declared_inverse_says_how_to_put_it_back() {
        let mut surface = surface();
        surface.effect = "write".into();
        surface.destructive = false;
        surface.reversible_by = Some("github.org.add_member".into());
        surface.reversible_label = Some("Invite GitHub organization member".into());
        let request = build(
            &spec("github.write", "Write to GitHub"),
            Some(&surface),
            &json!({"login": "sam"}),
            "why",
        );
        assert_eq!(
            request.reversal,
            ActionReversal::DeclaredInverse {
                action: "github.org.add_member".into(),
                label: "Invite GitHub organization member".into(),
            }
        );
    }

    #[test]
    fn destructive_or_delete_without_declared_reversal_is_undeclared() {
        for (effect, destructive) in [("write", true), ("delete", false)] {
            let mut surface = surface();
            surface.system = "Google Workspace".into();
            surface.system_id = "google".into();
            surface.action_id = "google.directory.suspend_user".into();
            surface.description = "Suspend one Google Workspace account by stable user ID".into();
            surface.subject_pointers = vec!["/user_id".into()];
            surface.effect = effect.into();
            surface.destructive = destructive;
            surface.reversible_by = None;
            surface.reversible_label = None;
            surface.reissue = None;
            surface.reissue_caveat = None;
            let request = build(
                &spec(
                    "google.directory.suspend_user",
                    "Suspend a Google Workspace account",
                ),
                Some(&surface),
                &json!({"user_id": "123456789", "suspended": true}),
                "why",
            );
            assert_eq!(request.reversal, ActionReversal::Undeclared);
        }
    }

    #[test]
    fn external_send_cannot_be_taken_back() {
        let mut surface = surface();
        surface.reissue = None;
        surface.reissue_caveat = None;
        surface.effect = "write".into();
        surface.destructive = false;
        surface.external_destination = true;
        let request = build(
            &spec("slack.post", "Write to Slack"),
            Some(&surface),
            &json!({"channel": "alerts", "text": "hi"}),
            "why",
        );
        assert_eq!(request.reversal, ActionReversal::Sent);
    }

    #[test]
    fn no_surface_falls_back_to_the_label() {
        let request = build(
            &spec("dex.apply_fix", "Apply the fix"),
            None,
            &json!({}),
            "why",
        );
        assert_eq!(request.title, "Apply the fix");
        assert_eq!(request.verb, "Apply");
        assert_eq!(request.system, "");
        assert_eq!(request.reversal, ActionReversal::Undeclared);
        assert_eq!(request.group_key, "dex.apply_fix");
    }

    #[test]
    fn confirmation_plumbing_is_not_a_change_line() {
        let request = build(
            &spec("github.write", "Write to GitHub"),
            Some(&surface()),
            &json!({"org": "deixic", "username": "sam", "confirmation": {"token": "x"}}),
            "why",
        );
        assert_eq!(
            request.changes,
            vec![
                "Deixic organization".to_owned(),
                "GitHub member sam".to_owned()
            ]
        );
    }
}
