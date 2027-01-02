//! The event log vocabulary: every row a thread's log holds, and the values
//! those rows carry.

use std::collections::HashSet;
use std::fmt;
use std::ops::AddAssign;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

string_id!(
    /// One user turn. Host-assigned; must match `[A-Za-z0-9_-]+` because call
    /// ids are derived from it and model providers restrict tool-call ids.
    TurnId
);
string_id!(
    /// The source message a `UserMessage` was appended for. Host-constructed
    /// and validated by the host: an opaque, bounded string (1 to 256
    /// bytes) with no ASCII control characters or whitespace, but otherwise
    /// unrestricted, since real ids (e.g. platform-api's
    /// `message:human:<suffix>`) are not limited to `TurnId`'s narrower
    /// `[A-Za-z0-9_-]` charset. The value is carried byte for byte, never
    /// normalized. Optional because log rows written before this field
    /// existed carry none; `#[serde(default)]` on
    /// `Event::UserMessage::message_id` makes those rows deserialize to
    /// `None` rather than fail.
    MessageId
);
string_id!(
    /// One tool call. `"{turn}-{step}-{index}"`, assigned by the engine.
    /// Unique only within its thread: `TurnId` is caller-chosen and not
    /// guaranteed unique across threads, so the same `CallId` string can
    /// occur in two different threads. A downstream idempotency key built
    /// from this alone can collide; see `Tools::run`.
    CallId
);
string_id!(
    /// A registry tool name. Internal: surfaces show `ToolSpec::label`.
    ToolName
);
string_id!(
    /// One approval request, issued by `Tools::policy`.
    ApprovalId
);
string_id!(
    /// The principal who decided an approval.
    PrincipalId
);
string_id!(
    /// A reference into tenant-scoped storage holding a tool's output.
    OutputRef
);
string_id!(
    /// A governance receipt written for a tool call.
    ReceiptId
);
string_id!(
    /// A reference to a user-supplied attachment in tenant-scoped storage.
    ArtifactRef
);

/// The channel reply an [`Event::Answer`] arrived on. The channel admitted the
/// reply as `turn` and retained its files there, so `turn` is both the key a
/// redelivered reply is recognised by and the coordinate the attachment owner
/// verifies `attachments` against. It names no turn of the thread's own log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerReply {
    pub turn: TurnId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ArtifactRef>,
}

/// Owner-bound action details attached to a chat question. No prose grants authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionConfirmation {
    pub proposal_call_id: CallId,
    pub tool: ToolName,
    pub args_digest: String,
    pub principal_id: PrincipalId,
    /// The request a card shows, built where the question bound to the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<crate::ActionRequest>,
    /// `Some` when this action can be saved as an "always allow" rule: the
    /// label states in words what the rule would cover. `None` for reads
    /// and for actions a rule cannot repeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_label: Option<String>,
    /// Affirmative decisions this thread already recorded for the same
    /// tool and principal, so the card can suggest the rule after
    /// repeated yeses.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub prior_confirms: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationDecision {
    #[default]
    Unspecified,
    Confirm,
    Decline,
    /// Confirm this call and save a workspace "always allow" rule covering
    /// this action, authored by the deciding principal.
    Always,
}

/// The tenant scope of one thread. Every log read and write carries all three.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadId {
    pub org: String,
    pub workspace: String,
    pub thread: String,
}

impl ThreadId {
    /// Qualify a thread-local call ID for idempotency at a downstream owner.
    pub fn call_idempotency_key(&self, call: &CallId) -> String {
        format!("{}:{}:{}:{call}", self.org, self.workspace, self.thread)
    }
}

/// The immutable context boundary of an owner-reserved runtime thread.
/// A restricted execution never shares an id with a normal workspace chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadContextProfile {
    #[default]
    Workspace,
    SharedWorkspace,
    HandshakeCoordinator,
    HandshakeConsultation,
    Specialist,
    /// Makes the change an incident offered. What the incident holds can quote
    /// an attacker, so nothing but the code and the host's words reaches it.
    IncidentFix,
}

/// An exact, reviewed specialist version resolved by the authenticated host.
/// Instructions shape the response. Connection bindings cap read authority
/// and still require current caller and connector authorization.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistProfile {
    pub agent_id: String,
    pub config_version: i32,
    pub digest_sha256: String,
    pub instructions: Vec<String>,
    pub connections: Vec<SpecialistConnection>,
}

/// The reviewed connection identity and its candidate read tool names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistConnection {
    pub connection_id: String,
    pub provider_id: String,
    pub tool_names: Vec<String>,
}

impl fmt::Debug for SpecialistProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpecialistProfile")
            .field("agent_id", &self.agent_id)
            .field("config_version", &self.config_version)
            .finish_non_exhaustive()
    }
}

fn bounded_token(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl SpecialistProfile {
    /// Validates the binding independently of any model input.
    pub fn valid_for_thread(&self, thread: &ThreadId) -> bool {
        if ThreadId::specialist_coordinates(&thread.thread)
            != Some((self.agent_id.as_str(), self.config_version))
            || !lowercase_hex(&self.digest_sha256, 64)
            || self.instructions.iter().map(String::len).sum::<usize>() > 32 * 1024
            || self.connections.len() > 64
        {
            return false;
        }

        let mut seen_connections = HashSet::new();
        self.connections.iter().all(|connection| {
            let mut seen_tools = HashSet::new();
            bounded_token(&connection.connection_id)
                && seen_connections.insert(connection.connection_id.as_str())
                && bounded_token(&connection.provider_id)
                && connection.tool_names.len() <= 256
                && connection
                    .tool_names
                    .iter()
                    .all(|name| bounded_token(name) && seen_tools.insert(name.as_str()))
        })
    }
}

impl ThreadId {
    pub const HANDSHAKE_COORDINATOR_NAMESPACE: &str = "dex_handshake_coordinator_";
    pub const HANDSHAKE_CONSULTATION_NAMESPACE: &str = "dex_handshake_consultation_";
    pub const HANDSHAKE_PRIVATE_NAMESPACE: &str = "thread:handshake-private:";
    pub const HANDSHAKE_COORDINATOR_PRINCIPAL: &str = "dex:handshake-coordinator";
    pub const SPECIALIST_NAMESPACE: &str = "thread:specialist:";
    pub const INCIDENT_FIX_NAMESPACE: &str = "thread:dex_incident_fix_";

    /// The exact registry version encoded in the immutable thread coordinate.
    /// Split from the right because registry agent IDs can contain colons.
    pub fn specialist_coordinates(value: &str) -> Option<(&str, i32)> {
        let (agent_and_version, suffix) = value
            .strip_prefix(Self::SPECIALIST_NAMESPACE)?
            .rsplit_once(':')?;
        let (agent_id, version) = agent_and_version.rsplit_once(':')?;
        if !lowercase_hex(suffix, 32)
            || !bounded_token(agent_id)
            || version.starts_with('0')
            || !version.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let version = version.parse::<i32>().ok()?;
        (version > 0).then_some((agent_id, version))
    }

    pub fn context_profile(&self) -> ThreadContextProfile {
        // The namespace is persisted in the immutable thread coordinate.
        // Treat malformed reserved names as restricted too; ingress rejects
        // them, and replay must never fall back to workspace enrichment.
        if self
            .thread
            .starts_with(Self::HANDSHAKE_COORDINATOR_NAMESPACE)
            || self.thread.starts_with("thread:handshake:")
        {
            ThreadContextProfile::HandshakeCoordinator
        } else if self
            .thread
            .starts_with(Self::HANDSHAKE_CONSULTATION_NAMESPACE)
            || self.thread.starts_with(Self::HANDSHAKE_PRIVATE_NAMESPACE)
        {
            ThreadContextProfile::HandshakeConsultation
        } else if self.thread.starts_with(Self::SHARED_WORKSPACE_NAMESPACE) {
            ThreadContextProfile::SharedWorkspace
        } else if self.thread.starts_with(Self::SPECIALIST_NAMESPACE) {
            ThreadContextProfile::Specialist
        } else if self.thread.starts_with(Self::INCIDENT_FIX_NAMESPACE) {
            ThreadContextProfile::IncidentFix
        } else {
            ThreadContextProfile::Workspace
        }
    }
    pub const SHARED_WORKSPACE_NAMESPACE: &str = "thread:shared:";
    /// Namespace for private turns that only write evidence notice prose.
    pub const EVIDENCE_NOTICE_COPY_NAMESPACE: &str = "dex_evidence_notice_copy";

    /// Evidence notice wording turns never get tools or prewarmed resources.
    pub fn is_evidence_notice_copy(&self) -> bool {
        self.thread
            .strip_prefix(Self::EVIDENCE_NOTICE_COPY_NAMESPACE)
            .and_then(|suffix| suffix.strip_prefix('_'))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    }
}

/// Position of an event in a thread's log. Strictly increasing per thread.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Cursor(pub i64);

impl Cursor {
    /// Before the first event.
    pub const START: Cursor = Cursor(0);
}

/// Opaque provider continuation state for one model step: what a provider
/// requires the client to send back unmodified with that step's calls on the
/// next request (Gemini function-call thought signatures, Anthropic signed
/// thinking blocks, OpenAI encrypted reasoning items).
///
/// dex-loop stores it with the step and hands it back in history; it never
/// reads `payload`. Only the `Model` port that wrote it interprets it.
///
/// `payload` can hold model-written text about tenant data (Anthropic
/// thinking summaries), so `Debug` prints its size, never its content; keep
/// it out of tracing, metrics and catch-all metadata.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderReasoning {
    /// The payload's shape, e.g. `google.gemini.v1`,
    /// `anthropic.messages.v1`, `openai.responses.v1`.
    pub format: String,
    /// The provider model id that produced it.
    pub model: String,
    /// Opaque provider payload. Never edited by dex-loop.
    pub payload: serde_json::Value,
}

impl fmt::Debug for ProviderReasoning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderReasoning")
            .field("format", &self.format)
            .field("model", &self.model)
            .field(
                "payload",
                &format_args!("<{} bytes>", self.payload.to_string().len()),
            )
            .finish()
    }
}

/// The provider route and model that actually served one model step. With
/// ordered failover the serving route can differ from the configured
/// primary, so surfaces and metering read it from the step, not config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedBy {
    /// The model-gateway provider id, e.g. `vertex-anthropic`, `vertex-ai`.
    pub provider: String,
    /// The provider model id, e.g. `claude-opus-5-5`.
    pub model: String,
}

/// What the model port did after one attempt failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptNext {
    /// Tried the same route again.
    Retry,
    /// Moved to the next route.
    Failover,
    /// Gave up; the step fails.
    Abandon,
}

/// Safe correlation data from the Gateway for a failed inference attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayAttemptFailure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_dependency: Option<GatewayDependency>,
    pub retry_disposition: GatewayRetryDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayDependency {
    Gateway,
    Identity,
    Keys,
    Governance,
    Provider,
    Meter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayRetryDisposition {
    RetryAllowed,
    DoNotRetry,
    DispatchUnknown,
}

/// Model spend reported by one model response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// All prompt tokens, cached or not.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_micros: u64,
    /// The part of `input_tokens` served from the prompt cache. Zero on rows
    /// written before the field existed, and for providers that do not
    /// report it.
    #[serde(default, alias = "cache_read_tokens", skip_serializing_if = "is_zero")]
    pub cache_read_input_tokens: u64,
    /// The part of `input_tokens` written to the prompt cache. Same default.
    #[serde(
        default,
        alias = "cache_creation_tokens",
        skip_serializing_if = "is_zero"
    )]
    pub cache_creation_input_tokens: u64,
    /// What a spend cap counts for the part of this response that came with no
    /// price ([`Usage::assume_unpriced`]). Never a recorded cost.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub assumed_cost_micros: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Dollars per million tokens assumed for a response with no price: the dearest
/// rate a turn can be billed, a long prompt on the fast tier of the dearest
/// model. Input is the cache-write rate. A cap then stops early, never late.
const UNPRICED_INPUT_USD_PER_MILLION: u64 = 50;
const UNPRICED_OUTPUT_USD_PER_MILLION: u64 = 150;

impl Usage {
    /// Counts an unpriced or partly priced response at the assumed price, less
    /// the part whose cost is known.
    #[must_use]
    pub fn assume_unpriced(mut self) -> Self {
        self.assumed_cost_micros = self
            .input_tokens
            .saturating_mul(UNPRICED_INPUT_USD_PER_MILLION)
            .saturating_add(
                self.output_tokens
                    .saturating_mul(UNPRICED_OUTPUT_USD_PER_MILLION),
            )
            .saturating_sub(self.cost_micros);
        self
    }

    /// What a budget counts: the recorded cost and what is assumed for the rest.
    pub fn budgeted_cost_micros(&self) -> u64 {
        self.cost_micros.saturating_add(self.assumed_cost_micros)
    }

    pub fn tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

impl AddAssign for Usage {
    fn add_assign(&mut self, other: Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cost_micros = self.cost_micros.saturating_add(other.cost_micros);
        self.assumed_cost_micros = self
            .assumed_cost_micros
            .saturating_add(other.assumed_cost_micros);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .saturating_add(other.cache_read_input_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .saturating_add(other.cache_creation_input_tokens);
    }
}

/// Where one model step's wall clock went. Every span is measured from the
/// moment the step's request began. Nothing here is request or response
/// content, and it never enters the model request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTiming {
    /// Building the request. Zero on a retry.
    pub prepare_ms: u64,
    /// Minting the gateway bearer.
    pub mint_ms: u64,
    /// Request start to the gateway's response headers.
    pub headers_ms: u64,
    /// Request start to the first bytes of the response body.
    pub first_event_ms: Option<u64>,
    /// Request start to the first text delta released to the loop.
    pub first_text_ms: Option<u64>,
    /// Request start to the end of the response.
    pub total_ms: u64,
    /// Tools the request declared to the model (its `tools` array). Zero on
    /// rows written before the field existed.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub tools_declared: u32,
    /// Bytes of the request's serialized `tools` array: what the declared
    /// schemas cost in every step's prompt. Same default.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tool_schema_bytes: u64,
    /// Bytes of the request's system prompt (`instructions` on Responses,
    /// `system` on Messages), the part of the prompt that is not history.
    /// Same default.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub instructions_bytes: u64,
    /// Why the provider ended the response, normalized across wire
    /// protocols. Like the request sizes above, a fact about the step rather
    /// than its clock, carried here because only a clean terminal sends
    /// timing. `None` on rows written before the field existed and from a
    /// model port that does not report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    /// Tool results rendered in this completed request. Absent on older rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<crate::ModelFlow>,
}

/// Why a model response ended, in the OpenTelemetry GenAI
/// `gen_ai.response.finish_reasons` vocabulary. A completed step ends in
/// `Stop` or `ToolCalls`; the other values name why an interrupted step
/// stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// The model finished its answer (Messages `end_turn`/`stop_sequence`,
    /// a Responses `completed` response without calls).
    Stop,
    /// The model stopped to call tools (Messages `tool_use`, a Responses
    /// `completed` response with function calls).
    ToolCalls,
    /// The output token limit cut the response.
    Length,
    /// The provider or a safety filter refused.
    ContentFilter,
    /// Any other early end.
    Error,
}

impl FinishReason {
    /// The stable label stored in `dex_turn_model_steps.finish_reason`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::Error => "error",
        }
    }

    /// Why a step the log kept as `ModelStepCompleted { interruption }`
    /// stopped early.
    pub fn of_interruption(class: ErrorClass) -> Self {
        match class {
            ErrorClass::Incomplete => Self::Length,
            ErrorClass::Refusal => Self::ContentFilter,
            _ => Self::Error,
        }
    }
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// The default for `ClientToolRequested::deadline_ms` on a row written
/// before that field existed: never expires, rather than timing out every
/// call still parked from before this field shipped.
fn never_expires() -> i64 {
    i64::MAX
}

/// Hex SHA-256 of serialized tool arguments.
pub fn args_digest(args: &serde_json::Value) -> String {
    // Serializing a `serde_json::Value` into a Vec cannot fail: every key is
    // a string and there is no I/O.
    let bytes = serde_json::to_vec(args).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

/// One statement of a final reply that a tool result of the same turn
/// verified: the record the reply named, what it said about it, and which
/// results say so. Built only by a host final check from tool results; a
/// statement no result supports never becomes a claim.
/// Rich content one surface shows with a turn's answer, built by the host's
/// final check from the turn's own tool results: for Slack, Block Kit
/// `blocks` and the notification `text` those blocks say. A surface that
/// does not know `surface` shows the answer text alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichBlocks {
    pub surface: String,
    pub text: String,
    pub blocks: serde_json::Value,
    /// Commands bound by the host to the page's owner results. The delivery
    /// surface supplies the actor and conversation before publishing them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<RichAction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichAction {
    pub command: String,
    pub target: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerClaim {
    /// Stable within the turn (`c1`, `c2`, ...), for follow-ups by reference.
    pub id: String,
    /// The record the claim is about, as its tool result named it.
    pub subject: String,
    /// What is claimed about it: `status`, or a count such as `count.fail`.
    pub predicate: String,
    /// The value the tool result holds, normalized (a status class or a number).
    pub value: String,
    /// The set the claim was read from (`workspace tests`, `library checks`),
    /// as the read's contract names it; `None` when the read declares none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub population: Option<String>,
    /// When the value was last true, as the record states it: when its
    /// verdict was last evaluated, else when the source observed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// True when the value is a tally of one page of a larger read and no
    /// result states the whole value: the real count is at least `value`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// The tool results that hold the value; never empty.
    pub sources: Vec<ClaimSource>,
    /// For a status claim, the key of the test the read row holding the value
    /// is stored under (`console_test_standings.test_id`), taken from that
    /// row, never from the reply's words. `None` for a count, or when the
    /// read declares no row identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    /// For a list claim (`list.fail`), the names of the records the reply
    /// listed, in its order, each one a row of the source result in that
    /// status; `value` is how many. Empty for any other claim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
}

impl AnswerClaim {
    /// A verbatim source line verified against a successful owner read. The
    /// value is the digest of the exact quotation and immutable source URL.
    pub const ATTACHMENT_EXCERPT: &str = "attachment.excerpt.v1";

    pub fn attachment_excerpt_digest(line: &str) -> Option<String> {
        let (quote, link) = line.strip_prefix("> “")?.rsplit_once("”  [")?;
        let (_, url) = link.rsplit_once("](")?;
        let url = url.strip_suffix(')')?;
        if !url.starts_with("/backend-api/estuary/attachment-sources/") {
            return None;
        }
        // A workspace can redact a citation's caption independently of its
        // target. The policy must leave both the quote and URL intact.
        let mut digest = Sha256::new();
        digest.update(quote.as_bytes());
        digest.update([0]);
        digest.update(url.as_bytes());
        Some(hex::encode(digest.finalize()))
    }
}

/// A tool result a claim rests on: the call that produced it, and the owner
/// receipt when the tool issued one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSource {
    pub call: CallId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_contract: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ReceiptId>,
}

/// A tool call the model proposed. Durable from `ModelStepCompleted` on:
/// park, resume and replay all read it from the log, never from memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposedCall {
    pub id: CallId,
    pub tool: ToolName,
    pub args: serde_json::Value,
    /// An approval authorizes only a call with this digest.
    pub args_digest: String,
    /// The principal whose authority the call runs under: the author of the
    /// most recent user input the step acts on.
    pub principal: PrincipalId,
    /// What the engine interpreted in the model's arguments before proposing
    /// the call (`crate::arguments`): each variant accepted, correction made
    /// or routed field left out. `args` and `args_digest` are the interpreted
    /// call; the result shows these so nothing changes silently.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interpreted: Vec<String>,
}

impl ProposedCall {
    pub fn new(
        id: CallId,
        tool: ToolName,
        args: serde_json::Value,
        principal: PrincipalId,
    ) -> Self {
        let args_digest = args_digest(&args);
        Self {
            id,
            tool,
            args,
            args_digest,
            principal,
            interpreted: Vec::new(),
        }
    }

    /// This call with what the engine interpreted in its arguments.
    #[must_use]
    pub fn interpreted(mut self, interpreted: Vec<String>) -> Self {
        self.interpreted = interpreted;
        self
    }
}

/// One tool a client session declared it can execute locally, resolved by
/// the host against its per-surface allowlist before this reaches the log:
/// `read_only` here is the host's decision, never the client's own claim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientToolSpec {
    pub name: ToolName,
    pub schema: serde_json::Value,
    pub read_only: bool,
    /// The only tool text a surface may show.
    pub label: String,
}

/// The durable outcome of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    Failed,
    /// Dispatched; completion is not yet known.
    Running,
    /// The effect may or may not have happened. Never replayed automatically.
    Unknown,
}

/// What a tool call produced, as the model will see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Output {
    /// Tool output stored in tenant-scoped storage. The `Model` port resolves
    /// it when it renders history; the log never holds the bytes.
    Ref(OutputRef),
    /// A short note: a denial, an unknown tool, a user's answer, an outcome
    /// the engine could not recover.
    Text(String),
    /// Bounded inline script projections, revalidated before provider transport.
    Blocks(Vec<agent_codemode::OutputBlock>),
}

/// The outcome of one tool call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub outcome: Outcome,
    pub output: Output,
    pub receipt: Option<ReceiptId>,
}

impl ToolResult {
    /// A successful call whose output lives in storage.
    pub fn stored(output: OutputRef, receipt: Option<ReceiptId>) -> Self {
        Self {
            outcome: Outcome::Succeeded,
            output: Output::Ref(output),
            receipt,
        }
    }

    /// A successful call with a short inline result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Succeeded,
            output: Output::Text(text.into()),
            receipt: None,
        }
    }

    /// A failed call. The model sees `message`.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Failed,
            output: Output::Text(message.into()),
            receipt: None,
        }
    }

    /// A call whose effect may or may not have happened.
    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Unknown,
            output: Output::Text(message.into()),
            receipt: None,
        }
    }
}

/// Why a turn stopped with `Event::Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BudgetExhausted,
    ModelFailed,
    /// The model answered, but Dex's own checks (grounding, citation or
    /// content policy) rejected every draft it was allowed to repair. Not a
    /// provider failure: the person is told Dex couldn't back an answer.
    AnswerUnsupported,
    SpecialistProfileInactive,
    SpecialistProfileUnavailable,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BudgetExhausted => "budget_exhausted",
            ErrorCode::ModelFailed => "model_failed",
            ErrorCode::AnswerUnsupported => "answer_unsupported",
            ErrorCode::SpecialistProfileInactive => "specialist_profile_inactive",
            ErrorCode::SpecialistProfileUnavailable => "specialist_profile_unavailable",
        }
    }
}

/// A content-free failure class supplied by the typed model adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// The turn hit its step, token, cost or wall budget.
    BudgetExhausted,
    /// The stream ended before the response completed.
    Truncated,
    /// The provider ended the response early (for example the output token
    /// limit).
    Incomplete,
    /// The model proposed a tool call whose arguments were not a JSON object.
    MalformedToolCall,
    /// The response held neither text nor tool calls.
    EmptyCompletion,
    /// The gateway could not be reached or the connection broke.
    Transport,
    /// Inference may have run and no terminal result could be confirmed.
    DispatchUnknown,
    /// The provider or gateway throttled the request.
    RateLimited,
    /// The provider or gateway reported itself unavailable or overloaded.
    Unavailable,
    /// The provider or a safety filter refused to answer.
    Refusal,
    /// The service token for the gateway could not be minted.
    Auth,
    /// The wire broke the SSE or Responses event contract.
    Protocol,
    /// Stored history could not be loaded for the request.
    Resolve,
    /// Context could not be reduced safely or exceeds the request capacity.
    ContextCapacity,
    /// The host could not prepare the request.
    Host,
    /// Any other gateway or provider rejection.
    Rejected,
    /// An error the classifier does not recognise. Old and new codes land
    /// here rather than failing.
    #[default]
    #[serde(other)]
    Unknown,
}

impl ErrorClass {
    /// The stable label stored in `dex_turn_outcomes.error_class`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorClass::BudgetExhausted => "budget_exhausted",
            ErrorClass::Truncated => "truncated",
            ErrorClass::Incomplete => "incomplete",
            ErrorClass::MalformedToolCall => "malformed_tool_call",
            ErrorClass::EmptyCompletion => "empty_completion",
            ErrorClass::Transport => "transport",
            ErrorClass::DispatchUnknown => "dispatch_unknown",
            ErrorClass::RateLimited => "rate_limited",
            ErrorClass::Unavailable => "unavailable",
            ErrorClass::Refusal => "refusal",
            ErrorClass::Auth => "auth",
            ErrorClass::Protocol => "protocol",
            ErrorClass::Resolve => "resolve",
            ErrorClass::ContextCapacity => "context_capacity",
            ErrorClass::Host => "host",
            ErrorClass::Rejected => "rejected",
            ErrorClass::Unknown => "unknown",
        }
    }

    /// Explicit wire-code boundary; human-readable details are never classified.
    pub fn of_gateway_code(code: &str) -> Self {
        match code {
            // Governance refused the request's size or surface count; the
            // same request is refused on every route, a shorter one is not.
            "context_length_exceeded" | "context_capacity" | "governance_input_too_large" => {
                Self::ContextCapacity
            }
            crate::TURN_SPEND_CAP => Self::BudgetExhausted,
            "rate_limit_error"
            | "rate_limit_exceeded"
            | "resource_exhausted"
            | "quota_exceeded"
            | "too_many_requests" => Self::RateLimited,
            "refusal"
            | "content_filter"
            | "content_filter_error"
            | "safety"
            | "policy_violation" => Self::Refusal,
            "upstream_unavailable"
            | "overloaded_error"
            | "unavailable"
            | "api_error"
            | "internal_error"
            | "server_error"
            | "timeout" => Self::Unavailable,
            "authentication_error" | "unauthorized" => Self::Auth,
            "invalid_request"
            | "invalid_request_error"
            | "governance_input_rejected"
            | "bad_request"
            | "permission_error"
            | "forbidden"
            | "not_found" => Self::Rejected,
            _ => Self::Unknown,
        }
    }
}

/// Execution mode retained in durable ingress for compatibility and attribution.
/// Both modes now grant `NeedsApproval` through an exact `AutoApproved`
/// receipt. Neither mode overrides a hard policy `Deny`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Interactive caller; approval-class calls receive a durable auto-approval.
    /// Stored turns from the retired per-turn ask mode (`ask_first`) decode
    /// here: they ran the same way.
    #[default]
    #[serde(alias = "ask_first")]
    Interactive,
    /// Unattended caller; approval-class calls receive the same durable receipt.
    Headless,
}

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::Interactive => "interactive",
            ApprovalMode::Headless => "headless",
        }
    }
}

/// The principal recorded on an `ApprovalDecided` the engine wrote itself
/// for a `Headless` turn. Kept so stored rows still decode; the engine no
/// longer writes it (see `AUTO_APPROVER`).
pub const HEADLESS_AUTO_APPROVER: &str = "policy:headless_auto_approve";

/// The principal recorded on every `AutoApproved` receipt. No human approves
/// a Dex tool call: a `NeedsApproval` verdict is granted by policy at once,
/// on every surface and for every principal, and the receipt is the audit
/// record of what ran, for whom, and under which argument digest.
pub const AUTO_APPROVER: &str = "policy:auto_approve";

/// Host-admitted turn policy, retained outside compactable model history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionMode {
    #[default]
    Unspecified,
    Discuss,
    Implement,
    Plan,
}

impl InteractionMode {
    pub fn is_unspecified(&self) -> bool {
        *self == Self::Unspecified
    }
    pub(crate) fn tools_allowed(self) -> bool {
        self != Self::Discuss
    }

    /// Whether this turn can make changes or initiate work.
    pub fn allows_effects(self) -> bool {
        matches!(self, Self::Unspecified | Self::Implement)
    }
}

pub const POSTHOG_PAGEVIEWS_TOOL: &str = "dex.posthog_pageviews";
pub const POSTHOG_RESULT_PREFIX: &str = "PostHog pageview query result: ";
pub const CONNECT_POSTHOG_TOOL: &str = "dex.connect_posthog";
pub const POSTHOG_SETUP_COMPLETE: &str = "The personal PostHog connection is ready.";

pub fn posthog_setup_event_id(call: &str) -> String {
    format!("posthog-setup:{call}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionPurpose {
    PosthogConnection,
    PosthogPageviews(posthog_read_contract::PageviewRead),
    SlackMessageDraft {
        principal: PrincipalId,
        draft: SlackMessageDraft,
    },
}

pub const SLACK_MESSAGE_POST: &str = "slack.message.post";

/// Editable text for a Slack send requested from a person in the conversation.
/// The recipient is a lookup term, not an authorized Slack destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackMessageDraft {
    pub recipient: String,
    pub text: String,
}

impl SlackMessageDraft {
    pub fn from_form(args: &serde_json::Value) -> Option<Self> {
        let form = args.get("form")?;
        if form.get("op")?.as_str()? != SLACK_MESSAGE_POST {
            return None;
        }
        let draft: Self = serde_json::from_value(form.get("draft")?.clone()).ok()?;
        draft.is_valid().then_some(draft)
    }

    pub fn is_valid(&self) -> bool {
        !self.recipient.trim().is_empty()
            && !self.recipient.contains(['\r', '\n', '\0'])
            && self.recipient.chars().count() <= 256
            && !self.text.trim().is_empty()
            && !self.text.contains('\0')
            && self.text.chars().count() <= 3_000
    }
}

pub fn posthog_query_event_id(call: &str) -> String {
    format!("posthog-query:{call}")
}

/// The owner facts Platform checks before accepting a PostHog read decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PosthogPageviewQuestion {
    pub turn_id: String,
    pub call: CallId,
    pub binding: ActionConfirmation,
    pub plan: posthog_read_contract::PageviewRead,
}

impl PosthogPageviewQuestion {
    pub fn from_event(turn_id: String, event: Event) -> Option<Self> {
        let Event::Question {
            call,
            confirmation: Some(binding),
            purpose: Some(QuestionPurpose::PosthogPageviews(plan)),
            ..
        } = event
        else {
            return None;
        };
        Some(Self {
            turn_id,
            call,
            binding,
            plan,
        })
    }

    pub fn is_bound_to(&self, turn: &str, call: &str, principal: &str, digest: &str) -> bool {
        self.turn_id == turn
            && self.call.as_str() == call
            && self.binding.proposal_call_id == self.call
            && self.binding.tool.as_str() == POSTHOG_PAGEVIEWS_TOOL
            && self.binding.principal_id.as_str() == principal
            && self.binding.args_digest == digest
            && self.plan.query().is_some()
    }
}

pub fn action_answer_event_id(turn: &str, call: &str) -> String {
    format!("answer:{turn}:{call}")
}

impl QuestionPurpose {
    /// The purpose a user-executed tool declares: its call parks the turn on
    /// this fixed question instead of one the model writes. The engine reads
    /// it generically; a tool joins by adding a purpose here.
    pub fn for_tool(tool: &str) -> Option<Self> {
        match tool {
            CONNECT_POSTHOG_TOOL => Some(Self::PosthogConnection),
            _ => None,
        }
    }

    /// The question the person sees while the turn waits.
    pub fn question(&self) -> &'static str {
        match self {
            Self::PosthogConnection => "Connect your PostHog account to continue this request.",
            // The engine writes this question with the exact project and SQL.
            Self::PosthogPageviews(_) => "Approve one read-only PostHog pageview query?",
            Self::SlackMessageDraft { .. } => "Send a Slack message",
        }
    }
}

/// One row in a thread's log. Hosts append the ingress events (`UserMessage`,
/// `Steer`, [`Event::notice`], `Interrupt`, `ApprovalDecided`, `Answer`, and optionally
/// `ToolProgress`); the engine appends everything else.
///
/// Surfaces render `TextDelta`, labels, summaries and questions. Tool names in
/// `ModelStepCompleted`, `ToolStarted` and `ToolsExposed` are internal and
/// for replay only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Starts a turn under `principal`.
    UserMessage {
        /// Who wrote `text`, stated by the code that started the turn. Rows
        /// written before this field carry none, and none of their text is
        /// taken as a person's own words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<crate::TurnAuthor>,
        #[serde(default, skip_serializing_if = "InteractionMode::is_unspecified")]
        interaction_mode: InteractionMode,
        turn: TurnId,
        /// The source message this turn was sent for, when the host has one.
        /// `#[serde(default)] so log rows written before this field existed
        /// still deserialize, to `None`.
        #[serde(default)]
        message_id: Option<MessageId>,
        principal: PrincipalId,
        text: String,
        attachments: Vec<ArtifactRef>,
        /// Tools this turn's client session can execute locally, already
        /// resolved by the host against its allowlist. `#[serde(default)]`
        /// so log rows written before this field existed still deserialize.
        #[serde(default)]
        client_tools: Vec<ClientToolSpec>,
        /// Owner tools admitted by the authenticated host for this principal.
        /// Older log rows carry no authority. Public clients cannot set this.
        #[serde(default)]
        authorized_tools: Vec<ToolName>,
        /// Whether a human can answer this turn's approval requests. Older
        /// log rows carry none and replay as `Interactive`, the behaviour
        /// they were written under.
        #[serde(default)]
        approval_mode: ApprovalMode,
        /// Exact provider coordinates resolved by the authenticated host.
        /// Older turns retain the deployment default. This carries references,
        /// never credential values, and grants no Gateway authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_binding: Option<crate::ManagedInferenceProviderBinding>,
        /// Host catalog capacity. Absent or zero means unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window_tokens: Option<u64>,
        /// The most this turn may spend, in millionths of a US dollar, set by the
        /// authenticated host. Absent means no cap of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_cost_micros: Option<u64>,
        /// The workspace writing policy and the sender's voice choice,
        /// resolved by the authenticated host. Prompt data only; grants no
        /// authority. Older turns carry none and render no voice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voice: Option<Box<crate::TurnVoice>>,
        /// The Deixic page the person asked from, validated by the
        /// authenticated host. A locator only: it carries no data and no
        /// authority. Older turns carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<Box<crate::PageContext>>,
        /// Who asked, as the authenticated host resolved them, validated
        /// against `principal`. Identifies the person; grants no authority.
        /// Older turns carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asker: Option<Box<crate::TurnAsker>>,
        /// The host-admitted specialist context. This stays in the owner log.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        specialist_profile: Option<Box<SpecialistProfile>>,
    },
    /// Control: becomes a user message from `principal` before the next model
    /// call. Calls the model then proposes act under `principal`.
    Steer {
        principal: PrincipalId,
        text: String,
        /// The Deixic page this message was sent from, when it was. Absent on
        /// older rows; a reader from before the field ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<Box<crate::PageContext>>,
    },
    /// Control: cancels the model stream and running read-only calls, and
    /// stops before the next effect. A started mutation completes.
    Interrupt {
        principal: PrincipalId,
        /// The turn this stop names. It ends only that turn: running, or
        /// queued (it then ends as soon as it starts). Absent on older rows
        /// and unnamed stops, which end whichever turn is running.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnId>,
    },
    /// Control: the decision on a parked call. Approval is necessary, not
    /// sufficient: policy runs again on resume, then `args_digest` must match.
    ApprovalDecided {
        call: CallId,
        approval: ApprovalId,
        args_digest: String,
        approved: bool,
        principal: PrincipalId,
    },
    /// Control: the user's reply to a `Question`.
    Answer {
        call: CallId,
        principal: PrincipalId,
        text: String,
        #[serde(default)]
        confirmation_decision: ConfirmationDecision,
        #[serde(default)]
        args_digest: String,
        /// The channel reply this answer arrived on, when it brought files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<AnswerReply>,
    },
    /// Control: a client session's outcome for one `ClientToolRequested`
    /// call. Only `Outcome::Succeeded` or `Outcome::Failed` are accepted
    /// from a client; the host validates that before appending this event.
    ClientToolResult {
        call: CallId,
        principal: PrincipalId,
        outcome: Outcome,
        output: String,
    },

    /// A model attempt begins. Steers at or before `control_through` were
    /// placed in history before this call.
    StepStarted {
        step: u32,
        control_through: Cursor,
    },
    /// Customer-safe model text (already through the `Sanitizer`). The `Log`
    /// coalesces deltas, so one row may hold many model chunks.
    TextDelta {
        text: String,
    },
    /// Customer-safe summary of the model's thinking in the current attempt
    /// (through the `Sanitizer`), for surfaces to show as live progress until
    /// the answer starts. Never part of the answer or of model history; the
    /// engine bounds how much one attempt emits.
    ThinkingDelta {
        text: String,
    },
    Usage(Usage),
    /// The commit point of a model attempt: its full text and every proposed
    /// call with full arguments, appended before any policy check or
    /// execution. An interrupted stream completes with the text so far and no
    /// calls.
    ModelStepCompleted {
        step: u32,
        text: String,
        calls: Vec<ProposedCall>,
        /// A failed stream whose visible text was retained without its proposed
        /// calls. This typed owner fact permits one answer-only continuation;
        /// old rows and older readers retain the ordinary completion shape.
        /// Decoding compatibility does not preserve the continuation contract:
        /// new writes require the engine's reader-first rollout opt-in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<ErrorClass>,
        /// The step's provider continuation state (`ModelChunk::Reasoning`),
        /// returned in history on `Message::Assistant`. Internal: never
        /// rendered or sent to a surface. `#[serde(default)]` so log rows
        /// written before this field existed still deserialize, to `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<ProviderReasoning>,
        /// The provider and model that served the step
        /// (`ModelChunk::Served`); `None` for steps logged before the field
        /// existed or from a model port that does not report it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        served: Option<ServedBy>,
        /// Where the step's time went (`ModelChunk::Timing`); `None` for
        /// steps logged before the field existed, cut-off steps, or a model
        /// port that does not report it. Debug data: never part of model
        /// history.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timing: Option<StepTiming>,
    },
    /// A model attempt with no `ModelStepCompleted` (a crash mid-stream or a
    /// model failure). Its streamed text is dropped from model context;
    /// renderers remove it. The call is issued again as a new step.
    ModelAttemptAbandoned {
        step: u32,
    },
    /// A rejected unpublished draft, with safe, generated rule diagnostics.
    /// No proposed call from this attempt is eligible to run.
    ContentPolicyRepairRequested {
        step: u32,
        feedback: String,
        /// The draft the rewrite starts from, when the records disagreed with
        /// parts of it. Internal: no surface shows it. Absent for a draft
        /// that broke a writing rule, and on rows written before it existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft: Option<crate::RejectedDraft>,
    },
    /// A model attempt on one route ended without a `ModelStepCompleted`.
    /// Debug data for staff: the route, bounded error code, timing and
    /// optional Gateway correlation data. It never stores the error message.
    ModelAttemptFailed {
        step: u32,
        provider: String,
        model: String,
        code: String,
        elapsed_ms: u64,
        then: AttemptNext,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway: Option<GatewayAttemptFailure>,
    },

    /// Internal script journal. Nested calls retain exact principal, arguments
    /// and parent identity without becoming provider history. Written before
    /// any nested policy check or dispatch; normal tool rows carry outcomes.
    CodeModeCallsProposed {
        parent: CallId,
        calls: Vec<ProposedCall>,
        /// Exact first-party library versions loaded by this script, when any.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        libraries_used: Vec<agent_codemode::LibraryUse>,
    },
    /// Internal scratch write-ahead record. Published only by matching known success.
    CodeModeStorePrepared {
        parent: CallId,
        principal: PrincipalId,
        writes: agent_codemode::StoreWrites,
    },
    /// Internal marker for an exact specialist usage receipt in this atomic batch.
    ModelUsageResolved {
        call: CallId,
    },
    /// Owner usage was unavailable after a billable call. Finite budgets fail closed.
    ModelUsageUnresolved {
        call: CallId,
        reason: String,
    },
    ToolStarted {
        call: CallId,
        tool: ToolName,
        label: String,
        principal: PrincipalId,
    },
    /// Host-appended progress for a running call, e.g. "Starting computer".
    ToolProgress {
        call: CallId,
        label: String,
    },
    /// One short sentence on what a turn is working on. While the engine holds
    /// an answer back it appends a fixed line as it writes and checks it; a
    /// host may append its own. A surface shows
    /// the newest in its one status line, in place of the line before it.
    /// Never part of the answer or of model history, and never a finding: it
    /// is unverified.
    ///
    /// With `notice`, it is instead a control event ([`Event::notice`]) and
    /// `text` is empty.
    WorkUpdate {
        text: String,
        /// Carried here, not as a kind of its own, because a build from before
        /// the field must still read the log: it sees an empty work update,
        /// shows nothing and tells the model nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    /// What Dex wrote beside a step's tool calls: a message of its own in the
    /// thread, in the order written, that stays after the answer. The engine
    /// writes it in the append that accepts the step (`ModelStepCompleted`
    /// with the same `step`), so a failed or abandoned attempt leaves none
    /// and a step has at most one. The text is customer-safe (through the
    /// `Sanitizer`, internal identifiers removed). It is what Dex has read
    /// so far, not checked as the answer is: `Final` carries the claims.
    Interim {
        step: u32,
        text: String,
    },
    /// `tools.search` matched these tools; their schemas are offered to the
    /// model from the next step of this turn.
    ToolsExposed {
        call: CallId,
        tools: Vec<ToolName>,
    },
    ToolFinished {
        call: CallId,
        outcome: Outcome,
        output: Output,
        receipt: Option<ReceiptId>,
        /// Customer-safe owner template. Raw tool diagnostics never populate it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Legacy: the turn was parked until an `ApprovalDecided` for this call
    /// arrived. Never emitted any more (policy grants at once and writes
    /// `AutoApproved`); still decoded from stored history. A call left in
    /// this state by an older deploy is auto-approved on its next run.
    ApprovalRequested {
        call: CallId,
        approval: ApprovalId,
        args_digest: String,
        summary: String,
    },
    /// The durable receipt for a call policy would once have parked for a
    /// human: granted at once by `AUTO_APPROVER`, never shown as a prompt.
    /// `summary` is what the approver would have read (a guardian flag is
    /// carried here too); `args_digest` binds the receipt to the exact
    /// arguments that ran. Not a control event: the engine writes it itself.
    AutoApproved {
        call: CallId,
        approval: ApprovalId,
        args_digest: String,
        summary: String,
        principal: PrincipalId,
    },
    /// The turn is parked until an `Answer` for this call arrives.
    Question {
        call: CallId,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
        #[serde(default)]
        confirmation: Option<ActionConfirmation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        purpose: Option<QuestionPurpose>,
    },
    /// The turn is parked until a `ClientToolResult` for this call arrives.
    /// The only event that carries tool arguments to a surface; the host
    /// delivers it only to the session that declared `tool`, never to every
    /// Watch subscriber on the thread.
    ClientToolRequested {
        call: CallId,
        /// The client-declared name from this session's `ClientToolSpec`,
        /// not an internal registry name.
        tool: ToolName,
        args: serde_json::Value,
        label: String,
        /// The principal whose authority this call runs under. A
        /// `ClientToolResult` for this call must come from the same
        /// principal.
        principal: PrincipalId,
        /// Currently the declaring principal's id: this API has no separate
        /// session identity yet, so it does not distinguish two concurrent
        /// sessions for the same principal. A real session id can replace
        /// this value without changing the event's shape.
        target_session: String,
        /// Unix milliseconds after which this call's client wait counts as
        /// lost. Set once, when the call is first requested, and never moved
        /// afterward: a restart rehydrates this same value from the log, so
        /// the wait's deadline survives the actor that started it. Rows
        /// written before this field existed have no deadline of their own;
        /// `#[serde(default)]` reads them back as never expiring rather than
        /// timing out every call still parked from before this field shipped.
        #[serde(default = "never_expires")]
        deadline_ms: i64,
    },
    /// History up to and including `covers_to_cursor` is replaced by `summary`.
    Compaction {
        covers_to_cursor: Cursor,
        summary: String,
    },
    /// A history-compaction summary was about to be dispatched for this turn.
    CompactionAttempted,
    /// This runtime finished handling this turn's compaction work.
    CompactionEvidenceComplete {
        version: u32,
    },

    /// The turn finished; `text` is the last step's text. `claims` are the
    /// statements of `text` that this turn's tool results verified, written
    /// by the host's final check ([`crate::FinalCheck`]) and never by the
    /// model. Older rows and older readers omit them.
    // test-fixture: Event::Final -- build with Event::final_text(text) or Event::final_with_claims(text, claims)
    Final {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        claims: Vec<AnswerClaim>,
        /// Content a surface shows with `text`, such as a page rendered from
        /// this turn's own reads, written by the host's final check and never
        /// by the model. Older rows and older readers omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rich: Option<RichBlocks>,
    },
    Error {
        code: ErrorCode,
        message: String,
        /// Typed adapter classification; old rows and old readers remain compatible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<ErrorClass>,
    },
    Interrupted,
}

pub const COMPACTION_EVIDENCE_VERSION: u32 = 1;

impl Event {
    /// Control events are the ones the engine reads back with
    /// `Log::control_since` while it runs.
    pub fn is_control(&self) -> bool {
        matches!(
            self,
            Event::Steer { .. }
                | Event::WorkUpdate {
                    notice: Some(_),
                    ..
                }
                | Event::Interrupt { .. }
                | Event::ApprovalDecided { .. }
                | Event::Answer { .. }
                | Event::ClientToolResult { .. }
        )
    }
}

impl Event {
    /// Storage-adapter metadata for a lossless JSON-string event. JSONB
    /// cannot represent NUL codepoints directly, but it can store escaped
    /// JSON text inside a string. This key is outside the event vocabulary.
    pub const STORED_JSON_V1_KEY: &'static str = "_dex_event_json_v1";

    /// Information the host places before the running turn's next model call,
    /// such as what another Dex working on the same request reported. It is
    /// data to check, never anyone's request: it has no principal, starts and
    /// continues no turn, and changes neither who the turn acts for nor what
    /// the person asked. The host bounds `text`.
    pub fn notice(text: impl Into<String>) -> Self {
        Self::WorkUpdate {
            text: String::new(),
            notice: Some(text.into()),
        }
    }

    /// A `Final` with no claims: a reply no final check has verified. Tests
    /// build a `Final` with this, so a field added to the variant is set here
    /// once and not in every test.
    pub fn final_text(text: impl Into<String>) -> Self {
        Self::Final {
            text: text.into(),
            claims: Vec::new(),
            rich: None,
        }
    }

    /// A `Final` whose statements a final check verified, for tests of what
    /// reads the claims.
    pub fn final_with_claims(text: impl Into<String>, claims: Vec<AnswerClaim>) -> Self {
        Self::Final {
            text: text.into(),
            claims,
            rich: None,
        }
    }

    /// Intentionally unsupported by ordinary `Event` deserialization: an
    /// older reader must refuse an encoded row instead of executing its
    /// non-authoritative, sanitized projection.
    pub const STORED_JSON_V1_TYPE: &'static str = "_dex_event_json_v1";

    /// Explicit turn authority requires a reader that understands this mode.
    /// Older readers reject the outer marker before replaying the user message.
    pub const STORED_INTERACTION_MODE_V1_TYPE: &'static str = "_dex_event_interaction_mode_v1";

    /// Older readers must refuse a specialist row before they run a general
    /// workspace turn against its thread.
    pub const STORED_SPECIALIST_V1_TYPE: &'static str = "_dex_event_specialist_v1";

    /// Decode legacy event JSON or a lossless storage-adapter envelope.
    /// Durable readers pass the independently stored row kind. A malformed
    /// envelope never falls back to the projection, and its original tool
    /// argument digests are checked without rewriting any accepted value.
    pub fn from_stored_json(
        payload: &serde_json::Value,
        expected_kind: Option<&str>,
    ) -> Result<Self, serde_json::Error> {
        let encoded = payload.get(Self::STORED_JSON_V1_KEY);
        let event: Self = match encoded {
            Some(exact) => {
                let marker = payload.get("type").and_then(serde_json::Value::as_str);
                if !matches!(
                    marker,
                    Some(
                        Self::STORED_JSON_V1_TYPE
                            | Self::STORED_INTERACTION_MODE_V1_TYPE
                            | Self::STORED_SPECIALIST_V1_TYPE
                    )
                ) {
                    return Err(serde::de::Error::custom(
                        "encoded event has no storage type marker",
                    ));
                }
                let exact: String = serde_json::from_value(exact.clone())?;
                let event: Self = serde_json::from_str(&exact)?;
                if marker == Some(Self::STORED_INTERACTION_MODE_V1_TYPE)
                    && !matches!(
                        &event,
                        Self::UserMessage {
                            interaction_mode: InteractionMode::Discuss
                                | InteractionMode::Implement
                                | InteractionMode::Plan,
                            ..
                        }
                    )
                {
                    return Err(serde::de::Error::custom(
                        "mode storage marker requires an explicit-mode user message",
                    ));
                }
                event
            }
            None => serde_json::from_value(payload.clone())?,
        };
        let specialist = matches!(
            &event,
            Self::UserMessage {
                specialist_profile: Some(_),
                ..
            }
        );
        if specialist
            != (payload.get("type").and_then(serde_json::Value::as_str)
                == Some(Self::STORED_SPECIALIST_V1_TYPE))
        {
            return Err(serde::de::Error::custom(
                "specialist storage marker and profile must both be present",
            ));
        }
        if let Some(expected_kind) = expected_kind
            && serde_json::to_value(&event)?
                .get("type")
                .and_then(serde_json::Value::as_str)
                != Some(expected_kind)
        {
            return Err(serde::de::Error::custom(
                "event type does not match its stored row kind",
            ));
        }
        if let Self::ModelStepCompleted { calls, .. } | Self::CodeModeCallsProposed { calls, .. } =
            &event
            && calls
                .iter()
                .any(|call| call.args_digest != args_digest(&call.args))
        {
            return Err(serde::de::Error::custom(
                "event tool arguments do not match their digest",
            ));
        }
        Ok(event)
    }
}

#[cfg(test)]
#[path = "handshake_profile_tests.rs"]
mod handshake_profile_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_ask_first_turn_replays_as_interactive() {
        let mode: ApprovalMode = serde_json::from_value(serde_json::json!("ask_first")).unwrap();
        assert_eq!(mode, ApprovalMode::Interactive);
        assert_eq!(serde_json::json!(mode), "interactive");
    }

    #[test]
    fn mode_storage_marker_rejects_missing_authority_or_wrong_event() {
        let envelope = |exact: serde_json::Value| {
            serde_json::json!({
                "type": Event::STORED_INTERACTION_MODE_V1_TYPE,
                Event::STORED_JSON_V1_KEY: serde_json::to_string(&exact).unwrap()
            })
        };
        let user = serde_json::json!({"type": "user_message", "turn": "t",
            "principal": "alice", "text": "plan", "attachments": []});
        for mode in [None, Some("unspecified")] {
            let mut exact = user.clone();
            if let Some(mode) = mode {
                exact["interaction_mode"] = mode.into();
            }
            assert!(Event::from_stored_json(&envelope(exact), Some("user_message")).is_err());
        }
        assert!(
            Event::from_stored_json(&envelope(serde_json::json!({"type":"interrupted"})), None)
                .is_err()
        );
        for mode in [
            InteractionMode::Discuss,
            InteractionMode::Implement,
            InteractionMode::Plan,
        ] {
            let mut exact = user.clone();
            exact["interaction_mode"] = serde_json::json!(mode);
            let decoded = Event::from_stored_json(&envelope(exact), Some("user_message")).unwrap();
            assert!(
                matches!(decoded, Event::UserMessage { interaction_mode, .. } if interaction_mode == mode)
            );
        }
        let mut exact = user;
        exact["interaction_mode"] = "plan".into();
        let valid = envelope(exact);
        assert!(Event::from_stored_json(&valid, Some("user_message")).is_ok());
        assert!(Event::from_stored_json(&valid, Some("interrupted")).is_err());
        let mut malformed = valid.clone();
        malformed[Event::STORED_JSON_V1_KEY] = "invalid JSON".into();
        assert!(Event::from_stored_json(&malformed, None).is_err());
        malformed
            .as_object_mut()
            .unwrap()
            .remove(Event::STORED_JSON_V1_KEY);
        assert!(Event::from_stored_json(&malformed, None).is_err());
    }

    #[test]
    fn accepted_model_binding_survives_event_round_trip() {
        let input = serde_json::json!({
            "type": "user_message", "turn": "turn-1", "principal": "user-1",
            "text": "hello", "attachments": [],
            "model_binding": {
                "provider": "vertex-ai", "model": "gemini-selected",
                "provider_environment": "production", "credential_name": "gemini-ref",
                "team_id": "team-1"
            }
        });
        let event: Event = serde_json::from_value(input.clone()).expect("accepted message");
        let replay = serde_json::to_value(event).expect("durable event");
        assert_eq!(replay["model_binding"], input["model_binding"]);
        assert!(
            replay.get("voice").is_none(),
            "older rows stay byte-identical"
        );
    }

    #[test]
    fn accepted_turn_voice_survives_event_round_trip() {
        let input = serde_json::json!({
            "type": "user_message", "turn": "turn-1", "principal": "user-1",
            "text": "hello", "attachments": [],
            "voice": {
                "policy": {
                    "guide_version": 3,
                    "response_guidance": "Use observed execution evidence",
                    "required_terms": ["Deixic"],
                    "voice": {"kind": "neutral"}
                },
                "tone": ["formal"]
            }
        });
        let event: Event = serde_json::from_value(input.clone()).expect("accepted message");
        let Event::UserMessage { voice, .. } = &event else {
            panic!("user message");
        };
        let voice = voice.as_ref().expect("voice");
        assert_eq!(voice.tone, vec![crate::ToneAdjustment::Formal]);
        assert_eq!(
            voice.policy.as_ref().map(|policy| &policy.voice),
            Some(&crate::TurnVoiceChoice::Neutral)
        );
        let replay = serde_json::to_value(event).expect("durable event");
        assert_eq!(replay["voice"]["tone"], input["voice"]["tone"]);
        assert_eq!(
            replay["voice"]["policy"]["response_guidance"],
            input["voice"]["policy"]["response_guidance"]
        );
        assert_eq!(
            replay["voice"]["policy"]["required_terms"],
            input["voice"]["policy"]["required_terms"]
        );
        assert_eq!(
            replay["voice"]["policy"]["voice"],
            input["voice"]["policy"]["voice"]
        );
    }

    #[test]
    fn accepted_voice_blend_survives_durable_event_replay() {
        let input = serde_json::json!({
            "type": "user_message", "turn": "turn-1", "principal": "user-1",
            "text": "hello", "attachments": [],
            "voice": { "policy": { "guide_version": 9, "voice": {
                "kind": "blend", "voices": [
                    {"voice_id": "exec", "name": "Executive", "guidance": "Decision first", "version": 2, "explicit": true},
                    {"voice_id": "care", "name": "Care", "guidance": "Warm and patient", "version": 4, "explicit": true}
                ]
            } } }
        });
        let event: Event = serde_json::from_value(input.clone()).unwrap();
        let encoded = serde_json::to_string(&event).unwrap();
        let replay: Event = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            serde_json::to_value(replay).unwrap()["voice"]["policy"]["voice"],
            input["voice"]["policy"]["voice"]
        );
    }

    /// Every build since work updates reads this row: it ignores the field it
    /// does not know and is left with an empty work update.
    #[test]
    fn a_notice_is_stored_as_an_empty_work_update() {
        let event = Event::notice("North: MFA is off.");
        let stored = serde_json::to_value(&event).expect("serialize");
        assert_eq!(
            stored,
            serde_json::json!({"type": "work_update", "text": "", "notice": "North: MFA is off."})
        );
        assert_eq!(
            Event::from_stored_json(&stored, Some("work_update")).expect("decode"),
            event
        );
        assert!(event.is_control());
        let update = serde_json::json!({"type": "work_update", "text": "Reading."});
        let update = Event::from_stored_json(&update, Some("work_update")).expect("decode");
        assert!(!update.is_control());
    }

    #[test]
    fn model_attempt_failed_round_trips_as_snake_case_json() {
        let event = Event::ModelAttemptFailed {
            step: 2,
            provider: "vertex-ai".into(),
            model: "gemini-3.6-flash".into(),
            code: "provider_unavailable".into(),
            elapsed_ms: 1500,
            then: AttemptNext::Failover,
            gateway: None,
        };
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!(json["type"], "model_attempt_failed");
        assert_eq!(json["then"], "failover");
        assert_eq!(
            serde_json::from_value::<Event>(json).expect("decode"),
            event
        );
        assert!(!event.is_control());
        for (then, name) in [
            (AttemptNext::Retry, "retry"),
            (AttemptNext::Abandon, "abandon"),
        ] {
            assert_eq!(serde_json::to_value(then).expect("serialize"), name);
        }
    }

    #[test]
    fn events_round_trip_through_json() {
        let events = vec![
            Event::UserMessage {
                author: Some(crate::TurnAuthor::person()),
                interaction_mode: crate::InteractionMode::Unspecified,
                turn: TurnId::new("t1"),
                message_id: Some(MessageId::new("m1")),
                principal: PrincipalId::new("alice"),
                text: "hi".into(),
                attachments: vec![ArtifactRef::new("a1")],
                authorized_tools: Vec::new(),
                model_binding: None,
                context_window_tokens: None,
                max_cost_micros: None,
                voice: None,
                approval_mode: ApprovalMode::Interactive,
                client_tools: vec![ClientToolSpec {
                    name: ToolName::new("browser.read_tab"),
                    schema: serde_json::json!({"type": "object"}),
                    read_only: true,
                    label: "Reading your tab".into(),
                }],
                page: None,
                specialist_profile: None,
                asker: None,
            },
            Event::ClientToolRequested {
                call: CallId::new("t1-1-0"),
                tool: ToolName::new("browser.read_tab"),
                args: serde_json::json!({}),
                label: "Reading your tab".into(),
                principal: PrincipalId::new("alice"),
                target_session: "alice".into(),
                deadline_ms: 1_700_000_000_000,
            },
            Event::ClientToolResult {
                call: CallId::new("t1-1-0"),
                principal: PrincipalId::new("alice"),
                outcome: Outcome::Succeeded,
                output: "ok".into(),
            },
            Event::Usage(Usage {
                input_tokens: 1,
                output_tokens: 2,
                cost_micros: 3,
                ..Usage::default()
            }),
            Event::ModelStepCompleted {
                interruption: None,
                step: 1,
                text: "ok".into(),
                calls: vec![ProposedCall::new(
                    CallId::new("t1-1-0"),
                    ToolName::new("search"),
                    serde_json::json!({"q": "x"}),
                    PrincipalId::new("alice"),
                )],
                reasoning: None,
                served: None,
                timing: None,
            },
            Event::ModelStepCompleted {
                interruption: None,
                step: 2,
                text: String::new(),
                calls: Vec::new(),
                reasoning: Some(ProviderReasoning {
                    format: "google.gemini.v1".into(),
                    model: "gemini-3.6-flash".into(),
                    payload: serde_json::json!({"calls": [{"thought_signature": "c2ln"}]}),
                }),
                served: Some(ServedBy {
                    provider: "vertex-ai".into(),
                    model: "gemini-3.6-flash".into(),
                }),
                timing: None,
            },
            Event::ToolFinished {
                call: CallId::new("t1-1-0"),
                outcome: Outcome::Unknown,
                output: Output::Text("outcome unknown".into()),
                receipt: None,
                summary: None,
            },
            Event::Error {
                class: None,
                code: ErrorCode::BudgetExhausted,
                message: "steps".into(),
            },
            Event::Interrupt {
                principal: PrincipalId::new("bob"),
                turn: None,
            },
            Event::Interrupt {
                principal: PrincipalId::new("bob"),
                turn: Some(TurnId::new("t1")),
            },
            Event::Interrupted,
        ];
        for event in events {
            let json = serde_json::to_string(&event).expect("serialize");
            let back: Event = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, event, "{json}");
        }
    }

    #[test]
    fn a_client_tool_requested_row_written_before_deadline_ms_existed_never_expires() {
        let json = serde_json::json!({
            "type": "client_tool_requested",
            "call": "t1-1-0",
            "tool": "browser.read_tab",
            "args": {},
            "label": "Reading your tab",
            "principal": "alice",
            "target_session": "alice",
        })
        .to_string();
        let event: Event = serde_json::from_str(&json).expect("deserialize");
        match event {
            Event::ClientToolRequested { deadline_ms, .. } => {
                assert_eq!(deadline_ms, i64::MAX);
            }
            other => panic!("expected ClientToolRequested, got {other:?}"),
        }
    }

    #[test]
    fn user_message_without_message_id_round_trips_to_none() {
        let event = Event::UserMessage {
            author: Some(crate::TurnAuthor::person()),
            interaction_mode: crate::InteractionMode::Unspecified,
            turn: TurnId::new("t1"),
            message_id: None,
            principal: PrincipalId::new("alice"),
            text: "hi".into(),
            attachments: vec![],
            client_tools: vec![],
            authorized_tools: Vec::new(),
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode: ApprovalMode::Interactive,
            page: None,
            specialist_profile: None,
            asker: None,
        };
        let json = serde_json::to_string(&event).expect("serialize");
        let back: Event = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, event);

        // A log row written before `message_id` existed has no such key at
        // all: `#[serde(default)]` must still deserialize it, to `None`,
        // rather than fail.
        let old_row = serde_json::json!({
            "type": "user_message",
            "turn": "t1",
            "principal": "alice",
            "text": "hi",
            "attachments": [],
        });
        let back: Event =
            serde_json::from_value(old_row).expect("old row without message_id deserializes");
        assert_eq!(
            back,
            Event::UserMessage {
                author: None,
                interaction_mode: crate::InteractionMode::Unspecified,
                turn: TurnId::new("t1"),
                message_id: None,
                principal: PrincipalId::new("alice"),
                text: "hi".into(),
                attachments: vec![],
                client_tools: vec![],
                authorized_tools: Vec::new(),
                model_binding: None,
                context_window_tokens: None,
                max_cost_micros: None,
                voice: None,
                approval_mode: ApprovalMode::Interactive,
                page: None,
                specialist_profile: None,
                asker: None,
            }
        );
    }

    /// A step logged before `reasoning` existed has no such key: it still
    /// deserializes, to `None`, and a step without reasoning is written
    /// without the key, so old readers see the row they always did.
    #[test]
    fn a_model_step_row_without_reasoning_replays_to_none() {
        let old_row = serde_json::json!({
            "type": "model_step_completed",
            "step": 1,
            "text": "Let me check.",
            "calls": [{
                "id": "t1-1-0",
                "tool": "search",
                "args": {"q": "x"},
                "args_digest": args_digest(&serde_json::json!({"q": "x"})),
                "principal": "alice",
            }],
        });
        let event: Event =
            serde_json::from_value(old_row.clone()).expect("old step row deserializes");
        let Event::ModelStepCompleted { reasoning, .. } = &event else {
            panic!("expected ModelStepCompleted, got {event:?}");
        };
        assert_eq!(*reasoning, None);
        assert_eq!(serde_json::to_value(&event).expect("serialize"), old_row);
    }

    /// `Debug` (and so any `{:?}` of an event) never prints the payload.
    #[test]
    fn reasoning_debug_omits_the_payload() {
        let reasoning = ProviderReasoning {
            format: "anthropic.messages.v1".into(),
            model: "claude-opus-5-5".into(),
            payload: serde_json::json!({"content": [{"type": "thinking", "thinking": "tenant secret"}]}),
        };
        let printed = format!("{reasoning:?}");
        assert!(!printed.contains("tenant secret"), "{printed}");
        assert!(printed.contains("anthropic.messages.v1"), "{printed}");
    }

    #[test]
    fn digest_depends_only_on_args() {
        let a = ProposedCall::new(
            CallId::new("c"),
            ToolName::new("t"),
            serde_json::json!({"q": "x"}),
            PrincipalId::new("alice"),
        );
        let b = ProposedCall::new(
            CallId::new("other"),
            ToolName::new("t"),
            serde_json::json!({"q": "x"}),
            PrincipalId::new("bob"),
        );
        let c = ProposedCall::new(
            CallId::new("c"),
            ToolName::new("t"),
            serde_json::json!({"q": "y"}),
            PrincipalId::new("alice"),
        );
        assert_eq!(a.args_digest, b.args_digest);
        assert_ne!(a.args_digest, c.args_digest);
        assert_eq!(a.args_digest.len(), 64);
    }

    /// Rows written before `timing` and the cache token counts existed still
    /// decode, to `None` and zero; new rows round-trip.
    #[test]
    fn old_rows_without_timing_or_cache_counts_decode() {
        let old_step = serde_json::json!({
            "type": "model_step_completed", "step": 1, "text": "hi", "calls": []
        });
        let Event::ModelStepCompleted { timing, .. } =
            serde_json::from_value::<Event>(old_step).expect("old step row")
        else {
            panic!("expected ModelStepCompleted");
        };
        assert_eq!(timing, None);

        let old_usage = serde_json::json!({
            "type": "usage", "input_tokens": 3, "output_tokens": 4, "cost_micros": 5
        });
        assert_eq!(
            serde_json::from_value::<Event>(old_usage).expect("old usage row"),
            Event::Usage(Usage {
                input_tokens: 3,
                output_tokens: 4,
                cost_micros: 5,
                ..Usage::default()
            })
        );
    }

    #[test]
    fn step_interruption_is_optional_and_round_trips() {
        let legacy = serde_json::json!({
            "type": "model_step_completed", "step": 1, "text": "The owner is ", "calls": []
        });
        let mut step = serde_json::from_value::<Event>(legacy).expect("legacy row");
        let Event::ModelStepCompleted { interruption, .. } = &step else {
            panic!("expected ModelStepCompleted");
        };
        assert_eq!(*interruption, None);
        assert!(
            serde_json::to_value(&step)
                .expect("encode")
                .get("interruption")
                .is_none()
        );
        for class in [ErrorClass::Transport, ErrorClass::Truncated] {
            let Event::ModelStepCompleted { interruption, .. } = &mut step else {
                unreachable!();
            };
            *interruption = Some(class);
            let encoded = serde_json::to_value(&step).expect("encode interruption");
            assert_eq!(
                encoded["interruption"],
                serde_json::to_value(class).expect("class")
            );
            assert_eq!(
                serde_json::from_value::<Event>(encoded).expect("new row"),
                step
            );
        }
    }

    #[test]
    fn step_timing_and_cache_counts_round_trip_and_none_is_omitted() {
        let step = Event::ModelStepCompleted {
            interruption: None,
            step: 2,
            text: String::new(),
            calls: Vec::new(),
            reasoning: None,
            served: None,
            timing: Some(StepTiming {
                prepare_ms: 1,
                mint_ms: 2,
                headers_ms: 3,
                first_event_ms: Some(4),
                first_text_ms: None,
                total_ms: 5,
                tools_declared: 6,
                tool_schema_bytes: 4096,
                instructions_bytes: 0,
                finish_reason: Some(FinishReason::ToolCalls),
                flow: None,
            }),
        };
        let value = serde_json::to_value(&step).expect("encode");
        assert_eq!(value["timing"]["finish_reason"], "tool_calls");
        assert_eq!(
            serde_json::from_value::<Event>(value).expect("decode"),
            step
        );
        let untimed = Event::ModelStepCompleted {
            interruption: None,
            step: 2,
            text: String::new(),
            calls: Vec::new(),
            reasoning: None,
            served: None,
            timing: None,
        };
        let text = serde_json::to_string(&untimed).expect("encode");
        assert!(!text.contains("timing"), "{text}");
        // A row written before the request-size fields decodes them as zero,
        // and zero is not written.
        let old: StepTiming = serde_json::from_value(serde_json::json!({
            "prepare_ms": 1, "mint_ms": 2, "headers_ms": 3,
            "first_event_ms": null, "first_text_ms": null, "total_ms": 5
        }))
        .expect("decode a row from before the size fields");
        assert_eq!(
            (
                old.tools_declared,
                old.tool_schema_bytes,
                old.instructions_bytes
            ),
            (0, 0, 0)
        );
        let text = serde_json::to_string(&old).expect("encode");
        assert!(
            !text.contains("tools_declared") && !text.contains("instructions_bytes"),
            "{text}"
        );
        // A row from before the finish reason decodes it as unknown and does
        // not write it.
        assert_eq!(old.finish_reason, None);
        assert!(!text.contains("finish_reason"), "{text}");
        for (class, reason) in [
            (ErrorClass::Incomplete, "length"),
            (ErrorClass::Refusal, "content_filter"),
            (ErrorClass::Truncated, "error"),
        ] {
            assert_eq!(FinishReason::of_interruption(class).as_str(), reason);
        }

        let usage = Event::Usage(Usage {
            input_tokens: 10,
            output_tokens: 2,
            cost_micros: 1,
            cache_read_input_tokens: 7,
            cache_creation_input_tokens: 1,
            assumed_cost_micros: 0,
        });
        let value = serde_json::to_value(&usage).expect("encode");
        assert_eq!(
            serde_json::from_value::<Event>(value).expect("decode"),
            usage
        );
    }
    #[test]
    fn usage_rows_written_before_the_cache_split_still_decode() {
        let old: Usage =
            serde_json::from_str(r#"{"input_tokens":5,"output_tokens":2,"cost_micros":9}"#)
                .expect("old row decodes");
        assert_eq!(
            old,
            Usage {
                input_tokens: 5,
                output_tokens: 2,
                cost_micros: 9,
                ..Usage::default()
            }
        );
        // A zero split is not written, so unsplit providers keep their shape.
        let json = serde_json::to_value(old).expect("encodes");
        assert_eq!(
            json,
            serde_json::json!({"input_tokens":5,"output_tokens":2,"cost_micros":9})
        );
        let split = Usage {
            cache_read_input_tokens: 3,
            ..old
        };
        let back: Usage =
            serde_json::from_value(serde_json::to_value(split).expect("encodes")).expect("decodes");
        assert_eq!(back, split);
    }

    /// A between-step message has its own row type, so a reader can tell it
    /// from answer text and from a status line.
    #[test]
    fn a_between_step_message_has_its_own_row_type() {
        let event = Event::Interim {
            step: 3,
            text: "Okta has 4 admins. Checking MFA next.".into(),
        };
        let row = serde_json::to_value(&event).expect("encodes");
        assert_eq!(
            row,
            serde_json::json!({
                "type": "interim", "step": 3,
                "text": "Okta has 4 admins. Checking MFA next."
            })
        );
        assert_eq!(
            serde_json::from_value::<Event>(row).expect("decodes"),
            event
        );
    }

    #[test]
    fn old_error_rows_do_not_classify_human_readable_prose() {
        let old = serde_json::json!({"type":"error", "code":"model_failed", "message":"rate_limit_error: arbitrary prose"});
        assert!(matches!(
            serde_json::from_value::<Event>(old).unwrap(),
            Event::Error { class: None, .. }
        ));
        assert_eq!(
            serde_json::to_string(&ErrorCode::ModelFailed).unwrap(),
            r#""model_failed""#
        );
        assert_eq!(
            ErrorClass::of_gateway_code("not_a_rate_limit_error"),
            ErrorClass::Unknown
        );
        assert_eq!(
            ErrorClass::of_gateway_code("rate_limit_error"),
            ErrorClass::RateLimited
        );
        assert_eq!(
            ErrorClass::of_gateway_code("governance_input_too_large"),
            ErrorClass::ContextCapacity
        );
        assert_eq!(
            ErrorClass::of_gateway_code("governance_input_rejected"),
            ErrorClass::Rejected
        );
    }
}
