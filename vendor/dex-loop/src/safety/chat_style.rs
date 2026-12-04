//! What delivery does to a chat reply Dex wrote. Dex's words go out as it
//! wrote them, with two exceptions that are facts, not style: a turn whose
//! own call failed never tells the person about our failure
//! ([`without_platform_faults`]), and an answer says when its facts were read
//! ([`with_as_of`]). [`internal_ids`] finds identifiers only a machine reads,
//! for progress lines and measurement.

use crate::voice_check::{line_sentences, split_links};

/// What our side is called when a sentence reports it failing: a read, a
/// lookup, a service. A person's own connection ("the Okta connection
/// failed to sync") is theirs to fix and is not one of these.
const OUR_SIDE: [&str; 12] = [
    " read ",
    " reads ",
    " reads,",
    "read is ",
    "read was ",
    "lookup",
    "backend",
    "our side",
    "on our end",
    "internal service",
    "our service",
    "endpoint",
];

/// How a sentence says a read or service of ours is failing. "Failing"
/// alone describes a person's tests, so it is not one of these.
const FAULTS: [&str; 14] = [
    "unavailable",
    "read failed",
    "reads failed",
    "lookup failed",
    "could not be read",
    "couldn't be read",
    "erroring",
    "returned an error",
    "timed out",
    "timing out",
    " is down",
    " are down",
    "outage",
    "not responding",
];

/// What a reply says in place of our own fault: the answer may be
/// incomplete, and nothing about why.
pub const STILL_UPDATING: &str = "Part of this is still updating.";

/// `text` with the time its facts were read, when it rests on records that
/// carry one and does not say it already: "As of Nov 15, 19:10 UTC." from
/// the oldest of `as_of` (RFC 3339), so the reply never reads fresher than
/// its stalest fact. It goes before a closing question and its reply
/// instruction, so that prompt stays last.
/// Every claim cites its as-of time: this is that rule in code, not a
/// request in the prompt.
pub fn with_as_of(text: &str, as_of: &[String]) -> String {
    if text.to_lowercase().contains("as of ") {
        return text.to_owned();
    }
    let Some(oldest) = as_of
        .iter()
        .filter_map(|stamp| crate::human_text::as_of(stamp).map(|human| (stamp, human)))
        .min_by(|a, b| a.0.cmp(b.0))
        .map(|(_, human)| human)
    else {
        return text.to_owned();
    };
    let line = format!("As of {oldest}.");
    let body = text.trim_end();
    let block = match closing_prose(body) {
        ClosingProse::Block(block) => block,
        ClosingProse::OpenFence(fence) => {
            let before = body[..fence].trim_end();
            return if before.is_empty() {
                format!("{line}\n\n{}", &body[fence..])
            } else {
                format!("{before}\n\n{line}\n\n{}", &body[fence..])
            };
        }
    };
    if let Some(start) = closing_question_start(body, block) {
        if start == 0 {
            return format!("{line} {body}");
        }
        let before = &body[..start];
        let said = before.trim_end();
        let whitespace = &before[said.len()..];
        let separator = if whitespace.is_empty() {
            " "
        } else {
            whitespace
        };
        return format!("{said}{separator}{line}{separator}{}", &body[start..]);
    }
    format!("{body}\n\n{line}")
}

fn closing_question_start(body: &str, block: usize) -> Option<usize> {
    let sentences = line_sentences(&body[block..]);
    let (index, question) = sentences.iter().enumerate().rev().find(|(_, sentence)| {
        let prose = sentence.trim();
        !prose.starts_with('#') && prose.trim_end_matches(['*', '_']).ends_with('?')
    })?;
    sentences[index + 1..]
        .iter()
        .all(|sentence| {
            sentence
                .trim_start()
                .trim_start_matches(['*', '_'])
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("reply "))
        })
        .then_some(question.as_ptr() as usize - body.as_ptr() as usize)
}

enum ClosingProse {
    Block(usize),
    OpenFence(usize),
}

fn closing_prose(body: &str) -> ClosingProse {
    // Where each prose block starts: after a fence line, a heading or a blank
    // line.
    let mut starts = vec![0];
    let mut open_fence = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            open_fence = open_fence.is_none().then_some(offset);
            starts.push(offset + line.len());
        } else if open_fence.is_none() && (trimmed.starts_with('#') || trimmed.trim().is_empty()) {
            starts.push(offset + line.len());
        }
        offset += line.len();
    }
    if let Some(fence) = open_fence {
        return ClosingProse::OpenFence(fence);
    }
    let ends = starts
        .iter()
        .skip(1)
        .copied()
        .chain(std::iter::once(body.len()));
    // The prose blocks that hold text, in order.
    let blocks: Vec<usize> = starts
        .iter()
        .copied()
        .zip(ends)
        .filter(|(start, end)| start < end && !body[*start..*end].trim().is_empty())
        .map(|(start, _)| start)
        .collect();
    let last = *blocks.last().unwrap_or(&starts[starts.len() - 1]);
    let reply_only = body[last..]
        .trim_start()
        .trim_start_matches(['*', '_'])
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("reply "));
    // A reply instruction set apart by a blank line ("Want me to?\n\nReply
    // yes.") closes the question above it, so the question's block is the
    // closing prose.
    ClosingProse::Block(if reply_only && blocks.len() >= 2 {
        blocks[blocks.len() - 2]
    } else {
        last
    })
}

/// What the turn's own tool calls say about our side. Wording cannot tell
/// our fault from the person's facts: "3 endpoints are not responding" and
/// "the backup endpoint monitor is down" are about their systems, in the
/// same words a failed read of ours would be reported in. So a sentence is
/// replaced by [`STILL_UPDATING`] only in a turn where a call of ours did
/// not succeed; in any other turn every such sentence is the person's fact
/// and is delivered as written.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TurnReads {
    /// A tool call of this turn ended failed or with its outcome unknown.
    pub failed: bool,
}

impl TurnReads {
    /// Every call of the turn succeeded, or it made none.
    pub const SUCCEEDED: Self = Self { failed: false };
    /// A call of the turn did not succeed.
    pub const FAILED: Self = Self { failed: true };
}

/// `text` with each sentence that reports a read or service of ours as
/// failing replaced, once, by [`STILL_UPDATING`]. Call it only for a turn
/// whose own call did not succeed; every other sentence, line and code block
/// is kept exactly.
pub fn without_platform_faults(text: &str) -> String {
    let mut said_updating = false;
    let mut in_fence = false;
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if in_fence || line.trim_start().starts_with("```") {
            out.push(line.to_owned());
            continue;
        }
        let mut rebuilt = String::new();
        for sentence in line_sentences(line) {
            if is_platform_fault(sentence) {
                if !said_updating {
                    said_updating = true;
                    rebuilt.push_str(STILL_UPDATING);
                    rebuilt.push_str(&sentence[sentence.trim_end().len()..]);
                }
                continue;
            }
            rebuilt.push_str(sentence);
        }
        if rebuilt.trim().is_empty() && !line.trim().is_empty() {
            continue;
        }
        out.push(rebuilt.trim_end().to_owned());
    }
    out.join("\n")
}

/// Whether `sentence` reads like one telling the person that a read, lookup
/// or service of ours is unavailable or failing. The words alone do not say
/// whose system it is: [`without_platform_faults`] runs only when a call
/// of the turn failed ([`TurnReads::failed`]).
fn is_platform_fault(sentence: &str) -> bool {
    let lower = format!(" {} ", sentence.to_lowercase().replace('`', " "));
    OUR_SIDE.iter().any(|side| lower.contains(side)) && FAULTS.iter().any(|f| lower.contains(f))
}

/// What separates one word from the next when looking for an identifier.
fn is_id_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '/' | '`' | '(' | ')' | ',' | ';' | '"' | '\'' | '[' | ']'
        )
}

/// The internal identifiers in the prose of `text`: links count as their
/// labels, so an id inside a URL is not one a person reads.
pub fn internal_ids(text: &str) -> Vec<String> {
    let (_, prose) = split_links(text);
    let mut ids: Vec<String> = prose
        .split(is_id_separator)
        .filter_map(internal_id)
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// `word` without the punctuation around it, when it is an internal
/// identifier: a UUID, or a prefix and a long lowercase hex tail
/// (`conn_oauth_0123456789abcdef`, `org_0123456789abcdef`,
/// `source:0123456789abcdef`).
fn internal_id(word: &str) -> Option<&str> {
    let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let hex = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let uuid = word.len() == 36
        && word.split('-').map(str::len).eq([8usize, 4, 4, 4, 12])
        && word.split('-').all(hex);
    let tail = word.rsplit(['_', ':']).next().unwrap_or("");
    let prefixed = tail.len() < word.len()
        && tail.len() >= 12
        && hex(tail)
        && tail.bytes().any(|b| b.is_ascii_digit());
    (uuid || prefixed).then_some(word)
}

#[cfg(test)]
mod edge_case_tests {
    use super::*;
    use crate::voice_check::line_sentences;

    const AS_OF: &str = "2026-11-15T19:10:00Z";

    #[test]
    fn a_fault_after_an_emphasized_link_is_one_sentence_and_withheld() {
        let text =
            "The lookup for **<https://github.com/acme|GitHub>** timed out. Two repos are public.";
        let out = without_platform_faults(text);
        assert!(!out.contains("timed out"), "{out}");
        assert!(out.starts_with(STILL_UPDATING), "{out}");
        assert!(out.ends_with("Two repos are public."), "{out}");
    }

    #[test]
    fn a_count_after_an_independent_fault_stays_in_the_reply() {
        let text = "The directory lookup timed out. 2 devices are unencrypted.";
        assert_eq!(
            without_platform_faults(text),
            "Part of this is still updating. 2 devices are unencrypted."
        );
    }

    #[test]
    fn an_emphasized_evidence_link_survives_a_separate_fault_sentence() {
        let text = "Evidence: **<https://example.com/report|Quarterly report>** The directory lookup timed out.";
        assert_eq!(
            without_platform_faults(text),
            "Evidence: **<https://example.com/report|Quarterly report>** Part of this is still updating."
        );
    }

    #[test]
    fn literal_brackets_inside_a_link_label_do_not_expose_a_fault() {
        let text = "The lookup for [Error guide. Search for `unexpected [`](https://example.com/errors) timed out.";
        assert_eq!(without_platform_faults(text), STILL_UPDATING);
    }

    #[test]
    fn a_link_label_with_brackets_stays_one_link() {
        let line =
            "Read [the [beta] guide. Part 2](https://x.example/guide) before you start. Done?";
        let sentences = line_sentences(line);
        assert_eq!(sentences.len(), 2, "{sentences:?}");
        assert!(sentences[0].contains("(https://x.example/guide)"));
    }

    #[test]
    fn an_abbreviation_does_not_split_a_receipt_target() {
        assert_eq!(
            line_sentences("I filed **ticket no.** 742. It is open.").len(),
            2
        );
        assert_eq!(
            line_sentences("I filed ticket no. 742. It is open.").len(),
            2
        );
    }

    #[test]
    fn the_as_of_line_stays_before_a_question_whose_reply_instruction_is_set_apart() {
        let reply = "That test is overdue.\n\nWant me to assign it to you?\n\nReply yes.";
        let out = with_as_of(reply, &[AS_OF.to_owned()]);
        let as_of = out.find("As of").expect(&out);
        assert!(as_of < out.find("Want me").expect(&out), "{out}");
        assert!(out.ends_with("Reply yes."), "{out}");
    }

    #[test]
    fn the_as_of_line_never_lands_inside_an_unclosed_fence() {
        let reply = "Here is the query:\n\n```sql\nSELECT 1";
        let out = with_as_of(reply, &[AS_OF.to_owned()]);
        let fence = out.find("```").expect(&out);
        assert!(out.find("As of").expect(&out) < fence, "{out}");
        assert!(out.ends_with("SELECT 1"), "{out}");
    }
}
