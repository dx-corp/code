//! Who wrote the text of a turn, stated by the code that starts the turn.
//!
//! Much of what starts a turn under a person's id was never typed by them: a
//! watch that fired, a digest, a swarm brief. Code that needs the person's own
//! words reads them from here and never works it out from the text, or from a
//! missing message id.

use serde::{Deserialize, Serialize};

/// The moment a person asked for work that then runs in another conversation,
/// such as a helper's or a watch's. The host writes it from its own record of
/// who started the work, never from the work's text or from a model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedIn {
    /// The conversation the work was started from, in the same workspace.
    pub thread: String,
    /// The turn that started it.
    pub turn: crate::TurnId,
    /// When it was started, in Unix milliseconds on the database's clock. What
    /// the person said by then is the request. What they say later can only
    /// stop or narrow it.
    pub at_ms: i64,
}

/// Who started a turn, and which of its words are theirs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum TurnAuthor {
    /// The product started the turn: a schedule, watch, digest, swarm brief or
    /// report. None of its text is a person's.
    Host {
        /// What the product asks for, when the turn's text holds more than
        /// that. Findings, tool results, record names and anything quoted are
        /// data: they are never part of it. Empty when the turn only reports.
        /// Absent when all of the text is the product's own instruction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asks: Option<String>,
        /// Where the person asked for this, when that is another conversation.
        /// A change is then weighed against what they asked there, and the
        /// text of this turn authorizes nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_in: Option<AskedIn>,
    },
    /// A person started the turn, on any surface, or an agent acting with that
    /// person's own sign-in.
    Person {
        /// The person's own words, when the turn's text holds more than them,
        /// such as earlier Slack messages from other people. Empty when the
        /// person only pressed a button. Absent when all of the text is theirs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wrote: Option<String>,
    },
    /// The product started the turn because a person accepted an offer of
    /// Dex's in another conversation. None of its text is a person's. A change
    /// is weighed against the offer and their reply as two facts, and only
    /// when that conversation shows the offer was made to them. A build that
    /// does not know this author cannot read the turn, so it neither admits
    /// nor resumes it: it would weigh the bare reply instead.
    Accepted {
        /// Where the person replied.
        asked_in: AskedIn,
        /// The offer, in the product's declared words.
        offer: String,
    },
}

impl TurnAuthor {
    /// The product started the turn, and all of its text is the product's own
    /// instruction. Never for text that quotes anything.
    pub const fn host() -> Self {
        Self::Host {
            asks: None,
            asked_in: None,
        }
    }

    /// The product started the turn to ask for `asks`. The rest of the text
    /// is data.
    pub fn host_asking(asks: &str) -> Self {
        Self::Host {
            asks: Some(asks.to_owned()),
            asked_in: None,
        }
    }

    /// The product started the turn to tell something. Nothing in its text
    /// asks for anything.
    pub fn host_report() -> Self {
        Self::host_asking("")
    }

    /// A turn the product started, for work a person asked for in `place`.
    /// It also states that its own text asks for nothing: a build that does
    /// not know `asked_in` then refuses a change instead of weighing it
    /// against text Dex wrote.
    #[must_use]
    pub fn for_request_in(self, place: AskedIn) -> Self {
        match self {
            Self::Host { .. } => Self::Host {
                asks: Some(String::new()),
                asked_in: Some(place),
            },
            Self::Person { .. } | Self::Accepted { .. } => self,
        }
    }

    /// Where the person asked for what this turn does, when that is another
    /// conversation.
    pub const fn asked_in(&self) -> Option<&AskedIn> {
        match self {
            Self::Host { asked_in, .. } => asked_in.as_ref(),
            Self::Accepted { asked_in, .. } => Some(asked_in),
            Self::Person { .. } => None,
        }
    }

    /// The offer a person accepted there, when that is what started the turn.
    pub fn accepted_offer(&self) -> Option<&str> {
        match self {
            Self::Accepted { offer, .. } => Some(offer),
            Self::Host { .. } | Self::Person { .. } => None,
        }
    }

    /// A person wrote all of the turn's text.
    pub const fn person() -> Self {
        Self::Person { wrote: None }
    }

    /// A person wrote `wrote`, and the product sends `sent`, which may add
    /// context around it.
    pub fn person_in(wrote: &str, sent: &str) -> Self {
        Self::Person {
            wrote: (wrote != sent).then(|| wrote.to_owned()),
        }
    }

    /// The person's own words in a turn sent as `text`. `None` when no person
    /// wrote any.
    pub fn words<'a>(&'a self, text: &'a str) -> Option<&'a str> {
        match self {
            Self::Host { .. } | Self::Accepted { .. } => None,
            Self::Person { wrote } => Some(wrote.as_deref().unwrap_or(text)),
        }
    }

    /// What the product asks for in a turn sent as `text`. `None` when a
    /// person started the turn, or when it only reports.
    pub fn asks<'a>(&'a self, text: &'a str) -> Option<&'a str> {
        match self {
            Self::Host { asks, .. } => Some(asks.as_deref().unwrap_or(text)),
            Self::Person { .. } | Self::Accepted { .. } => None,
        }
        .filter(|asks| !asks.is_empty())
    }
}
