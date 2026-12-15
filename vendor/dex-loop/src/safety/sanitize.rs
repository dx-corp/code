//! Customer-safe text: every text delta passes through a `Sanitizer` before
//! it is appended, so what streams is what persists.

use std::sync::Arc;

/// Makes one `DeltaFilter` per model call.
pub trait Sanitizer: Send + Sync {
    type Filter: DeltaFilter;

    fn filter(&self) -> Self::Filter;

    /// The filter for text the model reads back as a tool result. Names the
    /// model must send again (an owner read such as `GetExpiryForecast`)
    /// stay as they are here: rewritten to their customer label, the model
    /// called the label and every such read failed.
    fn tool_output_filter(&self) -> Self::Filter {
        self.filter()
    }
}

/// A streaming filter over one model call's text.
pub trait DeltaFilter: Send {
    /// Returns the text that is safe to emit now. Text that could still be the
    /// start of a forbidden term is held back.
    fn push(&mut self, text: &str) -> String;

    /// Returns whatever is still held back, filtered. Called once at the end.
    fn finish(&mut self) -> String;
}

/// Replaces forbidden terms (internal tool names, product and host names)
/// with customer-safe replacements, ASCII case-insensitively, holding back at
/// most one term's length of text. The host builds it from the registry
/// (tool name to label), the owner reads and writes Dex can name, and its
/// fixed lexicon. Each position is tried only against the terms that start
/// with its byte, so the cost grows with text length times the terms sharing
/// a first letter, not the whole lexicon.
#[derive(Clone, Debug, Default)]
pub struct Lexicon {
    terms: Arc<Terms>,
    /// The terms rewritten in tool results the model reads; `terms` less
    /// those added by [`Lexicon::with_reply_terms`].
    tool_terms: Arc<Terms>,
}

#[derive(Debug, Default)]
struct Terms {
    /// For each ASCII-lowercased first byte, its terms longest first, so the
    /// longest match wins.
    by_first: Vec<Vec<(String, String)>>,
}

impl Terms {
    fn starting_with(&self, byte: u8) -> &[(String, String)] {
        self.by_first
            .get(usize::from(byte.to_ascii_lowercase()))
            .map_or(&[], Vec::as_slice)
    }
}

impl Lexicon {
    pub fn new<T, R>(terms: impl IntoIterator<Item = (T, R)>) -> Self
    where
        T: Into<String>,
        R: Into<String>,
    {
        let terms = Arc::new(Terms::from(owned(terms)));
        Self {
            tool_terms: Arc::clone(&terms),
            terms,
        }
    }

    /// The same lexicon, with `terms` also rewritten in customer text but
    /// left as sent in tool results the model reads.
    #[must_use]
    pub fn with_reply_terms<T, R>(self, terms: impl IntoIterator<Item = (T, R)>) -> Self
    where
        T: Into<String>,
        R: Into<String>,
    {
        let mut all = self.terms.pairs();
        all.extend(owned(terms));
        Self {
            terms: Arc::new(Terms::from(all)),
            tool_terms: self.tool_terms,
        }
    }
}

fn owned<T, R>(terms: impl IntoIterator<Item = (T, R)>) -> Vec<(String, String)>
where
    T: Into<String>,
    R: Into<String>,
{
    terms
        .into_iter()
        .map(|(term, replacement)| (term.into(), replacement.into()))
        .filter(|(term, _)| !term.is_empty())
        .collect()
}

impl From<Vec<(String, String)>> for Terms {
    fn from(mut terms: Vec<(String, String)>) -> Self {
        terms.sort_by_key(|(term, _)| std::cmp::Reverse(term.len()));
        let mut by_first: Vec<Vec<(String, String)>> = vec![Vec::new(); 256];
        for (term, replacement) in terms {
            by_first[usize::from(term.as_bytes()[0].to_ascii_lowercase())]
                .push((term, replacement));
        }
        Self { by_first }
    }
}

impl Terms {
    fn pairs(&self) -> Vec<(String, String)> {
        self.by_first.iter().flatten().cloned().collect()
    }
}

impl Sanitizer for Lexicon {
    type Filter = LexiconFilter;

    fn filter(&self) -> LexiconFilter {
        LexiconFilter {
            terms: Arc::clone(&self.terms),
            held: String::new(),
        }
    }

    fn tool_output_filter(&self) -> LexiconFilter {
        LexiconFilter {
            terms: Arc::clone(&self.tool_terms),
            held: String::new(),
        }
    }
}

/// The per-call state of a `Lexicon`.
#[derive(Debug)]
pub struct LexiconFilter {
    terms: Arc<Terms>,
    held: String,
}

impl DeltaFilter for LexiconFilter {
    fn push(&mut self, text: &str) -> String {
        self.held.push_str(text);
        let (out, consumed) = scan(&self.terms, &self.held, false);
        self.held.drain(..consumed);
        out
    }

    fn finish(&mut self) -> String {
        let (out, _) = scan(&self.terms, &self.held, true);
        self.held.clear();
        out
    }
}

/// Emits `buf` with terms replaced. Unless `eof`, stops at the first position
/// where more text could still complete a term, and returns how many bytes it
/// consumed.
fn scan(terms: &Terms, buf: &str, eof: bool) -> (String, usize) {
    let bytes = buf.as_bytes();
    let mut out = String::with_capacity(buf.len());
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let terms = terms.starting_with(rest[0]);
        let could_grow = terms.iter().any(|(term, _)| {
            term.len() > rest.len() && term.as_bytes()[..rest.len()].eq_ignore_ascii_case(rest)
        });
        if could_grow && !eof {
            return (out, at);
        }
        let matched = terms.iter().find(|(term, _)| {
            rest.len() >= term.len() && rest[..term.len()].eq_ignore_ascii_case(term.as_bytes())
        });
        if let Some((term, replacement)) = matched {
            out.push_str(replacement);
            // The matched bytes equal the term up to ASCII case, so they end
            // on a char boundary of `buf`.
            at += term.len();
            continue;
        }
        let Some(ch) = buf[at..].chars().next() else {
            break;
        };
        out.push(ch);
        at += ch.len_utf8();
    }
    (out, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lexicon: &Lexicon, chunks: &[&str]) -> String {
        let mut filter = lexicon.filter();
        let mut out: String = chunks.iter().map(|chunk| filter.push(chunk)).collect();
        out.push_str(&filter.finish());
        out
    }

    #[test]
    fn replaces_terms_split_across_chunks() {
        let lexicon = Lexicon::new([
            ("linear.search_issues", "Linear search"),
            ("Maestro", "Dex"),
        ]);
        assert_eq!(
            run(
                &lexicon,
                &["I called line", "ar.search_iss", "ues via maes", "tro."]
            ),
            "I called Linear search via Dex."
        );
    }

    #[test]
    fn prefers_the_longest_term() {
        let lexicon = Lexicon::new([("maestro", "Dex"), ("maestro-runtime", "the runtime")]);
        assert_eq!(
            run(&lexicon, &["a maestro", "-runtime b"]),
            "a the runtime b"
        );
        assert_eq!(run(&lexicon, &["a maestro", " b"]), "a Dex b");
    }

    #[test]
    fn holds_back_only_a_possible_prefix() {
        let lexicon = Lexicon::new([("sandboxwich", "the computer")]);
        let mut filter = lexicon.filter();
        assert_eq!(filter.push("hello sandbox"), "hello ");
        assert_eq!(filter.push("wiches!"), "the computeres!");
        assert_eq!(filter.push("héllo sa"), "héllo ");
        assert_eq!(filter.finish(), "sa");
    }

    #[test]
    fn terms_match_whatever_case_they_start_with() {
        let lexicon = Lexicon::new([("ListVendorEvents", "vendor events"), ("lists", "x")]);
        assert_eq!(
            run(&lexicon, &["via listvendorevents and LISTVENDOREVENTS"]),
            "via vendor events and vendor events"
        );
        assert_eq!(run(&lexicon, &["Lists"]), "x");
    }

    #[test]
    fn reply_terms_stay_as_sent_in_tool_output() {
        let lexicon = Lexicon::new([("dex.workspace_read", "Reading the page")])
            .with_reply_terms([("GetExpiryForecast", "expiry forecast")]);
        let text = "read GetExpiryForecast via dex.workspace_read";
        assert_eq!(
            run(&lexicon, &[text]),
            "read expiry forecast via Reading the page"
        );
        let mut filter = lexicon.tool_output_filter();
        let mut out = filter.push(text);
        out.push_str(&filter.finish());
        assert_eq!(out, "read GetExpiryForecast via Reading the page");
    }

    #[test]
    fn empty_lexicon_passes_text_through() {
        let lexicon = Lexicon::default();
        let mut filter = lexicon.filter();
        assert_eq!(filter.push("héllo"), "héllo");
        assert_eq!(filter.finish(), "");
    }
}
