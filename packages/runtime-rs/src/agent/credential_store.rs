//! Credential Store - Secure In-Memory Credential Vault
//!
//! This module provides secure storage for credentials (API keys, tokens, etc.)
//! that are detected during agent execution. Instead of blocking tool calls
//! containing credentials, we:
//!
//! 1. Detect the credential in tool arguments
//! 2. Store it securely in memory with a unique reference ID
//! 3. Replace the raw credential with a reference token
//! 4. Keep model-authored references opaque through tool execution
//!
//! This approach allows users to provide test API keys without triggering
//! "credential leaked" errors while keeping raw credentials out of the
//! conversation context and model-directed tool arguments. Plaintext resolution
//! is available only to tests and the explicit `test-support` feature; normal
//! production builds keep these references opaque.
//!
//! # Reference Format
//!
//! Credentials are replaced with: `{{CRED|type|id}}`.
//! The older `{{CRED:type:id}}` form is accepted when reading stored data.
//! - `type`: The credential type (e.g., "api_key", "token")
//! - `id`: A unique identifier for retrieval
//!
//! # Example
//!
//! ```rust
//! use maestro_runtime::agent::credential_store::{CredentialStore, CredentialType};
//!
//! let mut store = CredentialStore::new();
//!
//! // Store a credential and get a reference
//! let reference = store.store("sk-ant-abc123", CredentialType::ApiKey);
//! // Returns something like: "{{CRED|api_key|a1b2c3d4e5f6}}"
//!
//! assert!(reference.starts_with("{{CRED|api_key|"));
//! ```
//!
//! # Thread Safety
//!
//! The `CredentialStore` is not thread-safe by itself. For concurrent access,
//! wrap it in a `Mutex` or `RwLock`.
//!
//! # Security Notes
//!
//! - Credentials are stored in memory only (not persisted to disk)
//! - Each session has its own credential store
//! - References are opaque and don't reveal credential content
//! - Store is cleared when dropped

use rand::RngExt;
use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fmt::Write;
use std::sync::{Arc, LazyLock, Mutex};
use zeroize::{Zeroize, Zeroizing};

mod pattern_misses;
pub(crate) use pattern_misses::PatternMisses;

/// Credential types that can be stored
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialType {
    /// API key (OpenAI, Anthropic, etc.)
    ApiKey,
    /// Bearer token
    Token,
    /// Password
    Password,
    /// Generic secret
    Secret,
    /// Private key (RSA, SSH, etc.)
    PrivateKey,
    /// Connection string (database, etc.)
    ConnectionString,
    /// Unknown credential type
    Unknown,
}

impl CredentialType {
    /// Convert to string representation for reference format
    fn as_str(&self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::Token => "token",
            Self::Password => "password",
            Self::Secret => "secret",
            Self::PrivateKey => "private_key",
            Self::ConnectionString => "connection_string",
            Self::Unknown => "unknown",
        }
    }

    /// Parse from string representation
    #[allow(dead_code)]
    fn from_str(s: &str) -> Self {
        match s {
            "api_key" => Self::ApiKey,
            "token" => Self::Token,
            "password" => Self::Password,
            "secret" => Self::Secret,
            "private_key" => Self::PrivateKey,
            "connection_string" => Self::ConnectionString,
            _ => Self::Unknown,
        }
    }
}

/// Stored credential metadata
#[derive(Clone)]
struct StoredCredential {
    /// The actual credential value
    value: Zeroizing<String>,
    /// Type of credential
    cred_type: CredentialType,
    /// How many times it's been resolved
    resolve_count: u32,
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredCredential")
            .field("cred_type", &self.cred_type)
            .field("resolve_count", &self.resolve_count)
            .finish_non_exhaustive()
    }
}

/// Accept current pipe-delimited and persisted legacy colon-delimited refs.
/// The current form cannot be mistaken for a `token: value` pair by Governance.
static REFERENCE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\{\{CRED[:|](api_key|token|password|secret|private_key|connection_string|unknown)[:|]([a-f0-9]{12})\}\}",
    )
    .expect("Invalid regex pattern")
});

fn is_well_formed_reference(reference: &str, kind: &str, id: &str) -> bool {
    reference == format!("{{{{CRED|{kind}|{id}}}}}")
        || reference == format!("{{{{CRED:{kind}:{id}}}}}")
}

const REFERENCE_PREFIX: &str = "{{CRED|";
const LEGACY_REFERENCE_PREFIX: &str = "{{CRED:";
const REFERENCE_STEM: &str = "{{CRED";
const REFERENCE_SUFFIX: &str = "}}";

fn credential_reference_like_ranges(input: &str) -> Vec<(usize, usize)> {
    credential_reference_like_ranges_with_scan_count(input).0
}

fn credential_reference_like_ranges_with_scan_count(input: &str) -> (Vec<(usize, usize)>, usize) {
    let mut ranges = Vec::new();
    let mut search_from = 0;
    let mut scanned_bytes = 0;

    while let Some(relative_start) = input[search_from..].find(REFERENCE_STEM) {
        scanned_bytes += relative_start + REFERENCE_STEM.len();
        let start = search_from + relative_start;
        if !input[start..].starts_with(REFERENCE_PREFIX)
            && !input[start..].starts_with(LEGACY_REFERENCE_PREFIX)
        {
            search_from = start + REFERENCE_STEM.len();
            continue;
        }
        scanned_bytes += 1;
        let payload_start = start + REFERENCE_PREFIX.len();
        let remainder = &input[payload_start..];
        let (boundary, boundary_scan_bytes) = next_reference_boundary(remainder);
        scanned_bytes += boundary_scan_bytes;

        let end = match boundary {
            Some(ReferenceBoundary::Closing(closing)) => {
                payload_start + closing + REFERENCE_SUFFIX.len()
            }
            Some(ReferenceBoundary::NestedTemplate(nested)) => {
                unclosed_reference_end(input, payload_start, payload_start + nested)
            }
            None => unclosed_reference_end(input, payload_start, input.len()),
        };

        ranges.push((start, end));
        search_from = end;
    }
    scanned_bytes += input.len().saturating_sub(search_from);

    (ranges, scanned_bytes)
}

enum ReferenceBoundary {
    Closing(usize),
    NestedTemplate(usize),
}

fn next_reference_boundary(input: &str) -> (Option<ReferenceBoundary>, usize) {
    let mut scanned_bytes = 0;
    let mut nested_template_depth = 0;
    let mut crossed_line_boundary = false;
    let mut multiline_nested_start = None;
    let mut awaiting_outer_close = false;
    let mut outer_close_line_breaks = 0;
    let mut skip_until = 0;
    for (offset, character) in input.char_indices() {
        scanned_bytes += character.len_utf8();
        if offset < skip_until {
            continue;
        }
        let remainder = &input[offset..];
        if character == '\n' || character == '\r' {
            let follows_carriage_return =
                character == '\n' && input.as_bytes().get(offset.saturating_sub(1)) == Some(&b'\r');
            if awaiting_outer_close && !follows_carriage_return {
                outer_close_line_breaks += 1;
                if outer_close_line_breaks > 1 {
                    let mut next_offset = offset + character.len_utf8();
                    if character == '\r' && input[next_offset..].starts_with('\n') {
                        next_offset += '\n'.len_utf8();
                    }
                    let closer_follows = input[next_offset..]
                        .trim_start_matches([' ', '\t'])
                        .starts_with(REFERENCE_SUFFIX);
                    if !closer_follows {
                        return (
                            Some(ReferenceBoundary::NestedTemplate(
                                multiline_nested_start.expect("awaiting nested template boundary"),
                            )),
                            scanned_bytes,
                        );
                    }
                }
            }
            crossed_line_boundary = true;
        }
        if character == '{' && remainder.starts_with("{{") {
            if remainder.starts_with(REFERENCE_PREFIX)
                || remainder.starts_with(LEGACY_REFERENCE_PREFIX)
            {
                return (
                    Some(ReferenceBoundary::NestedTemplate(offset)),
                    scanned_bytes,
                );
            }
            if crossed_line_boundary && multiline_nested_start.is_none() {
                multiline_nested_start = Some(offset);
            }
            skip_until = offset + "{{".len();
            nested_template_depth += 1;
            awaiting_outer_close = false;
            outer_close_line_breaks = 0;
            continue;
        }
        if character == '}' && remainder.starts_with(REFERENCE_SUFFIX) {
            if nested_template_depth == 0 {
                return (Some(ReferenceBoundary::Closing(offset)), scanned_bytes);
            }
            nested_template_depth -= 1;
            skip_until = offset + REFERENCE_SUFFIX.len();
            awaiting_outer_close = nested_template_depth == 0 && multiline_nested_start.is_some();
            outer_close_line_breaks = 0;
        }
    }
    (
        multiline_nested_start.map(ReferenceBoundary::NestedTemplate),
        scanned_bytes,
    )
}

fn unclosed_reference_end(input: &str, payload_start: usize, limit: usize) -> usize {
    let candidate = &input[payload_start..limit];
    let relative_end = candidate
        .char_indices()
        .find_map(|(offset, character)| {
            (character.is_whitespace() || matches!(character, '\'' | '"' | ',' | ';' | '}' | ']'))
                .then_some(offset)
        })
        .unwrap_or(candidate.len());
    payload_start + relative_end
}

fn redact_credential_references(input: &str, preserve_references: bool) -> String {
    let ranges = credential_reference_like_ranges(input);
    if ranges.is_empty() {
        return input.to_string();
    }

    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        output.push_str(&input[cursor..start]);
        let candidate = &input[start..end];
        let is_canonical = REFERENCE_PATTERN
            .find(candidate)
            .is_some_and(|matched| matched.start() == 0 && matched.end() == candidate.len());
        if preserve_references && is_canonical {
            output.push_str(candidate);
        } else {
            output.push_str("[REDACTED:credential_reference:portable-export]");
        }
        cursor = end;
    }
    output.push_str(&input[cursor..]);
    output
}

#[derive(Debug, Clone, Copy)]
enum ReplaceKind {
    Full,
    Bearer,
    Basic,
    Authorization,
    KeyValue,
    UriUserInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringRedactionContext {
    Shell,
    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellQuote {
    Single,
    AnsiCSingle,
    Double,
    Backtick,
}

#[derive(Debug)]
struct CredentialPattern {
    regex: Regex,
    kind: CredentialType,
    replace: ReplaceKind,
}

static CREDENTIAL_PATTERNS: LazyLock<Vec<CredentialPattern>> = LazyLock::new(|| {
    let pem_begin = [
        "-----BEGIN ",
        "(?:RSA |EC |DSA |OPENSSH )?PRIVATE",
        " KEY-----",
    ]
    .concat();
    let pem_end = [
        "-----END ",
        "(?:RSA |EC |DSA |OPENSSH )?PRIVATE",
        " KEY-----",
    ]
    .concat();
    let pgp_block = ["PGP", " PRIVATE", " KEY", " BLOCK"].concat();

    vec![
        CredentialPattern {
            regex: Regex::new(
                r#"(?i)(password|passwd|pwd|credential|credentials)(['"]?\s*[:=]\s*['"]?)([^\s'",;}{}\[\]]+)"#,
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::Password,
            replace: ReplaceKind::KeyValue,
        },
        CredentialPattern {
            regex: Regex::new(r"(?i)([a-z][a-z0-9+.-]*://[^:/\s@]+:)([^@\s]+)(@)")
                .expect("Invalid regex pattern"),
            kind: CredentialType::Password,
            replace: ReplaceKind::UriUserInfo,
        },
        CredentialPattern {
            regex: Regex::new(
                r#"(?i)(api[_-]?key|apikey|api[_-]?token|token|secret)(['"\s:=]+)([A-Za-z0-9_-]{20,})"#,
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::KeyValue,
        },
        CredentialPattern {
            regex: Regex::new(
                r#"(?i)(aws[_-]?secret[_-]?(?:access[_-]?)?key|secret[_-]?key)(['"\s:=]+)([A-Za-z0-9/+=]{40})"#,
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::Secret,
            replace: ReplaceKind::KeyValue,
        },
        CredentialPattern {
            regex: Regex::new(
                r#"(?i)(token|access[_-]?token|refresh[_-]?token|auth[_-]?token)(['"]?\s*[:=]\s*['"]?)([^\s'",;}{}\[\]]+)"#,
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::Token,
            replace: ReplaceKind::KeyValue,
        },
        CredentialPattern {
            regex: Regex::new(r"(?i)Bearer\s+([A-Za-z0-9._~+/\-]+=*)")
                .expect("Invalid regex pattern"),
            kind: CredentialType::Token,
            replace: ReplaceKind::Bearer,
        },
        CredentialPattern {
            regex: Regex::new(
                r"(?i)(\bAuthorization\s*:\s*Basic\s+)([A-Za-z0-9+/]+={0,2})",
            )
                .expect("Invalid regex pattern"),
            kind: CredentialType::Password,
            replace: ReplaceKind::Basic,
        },
        CredentialPattern {
            regex: Regex::new(
                r#"(?i)(\bAuthorization\s*:\s*[A-Za-z][A-Za-z0-9+.-]*\s+)((?:[A-Za-z0-9!#$%&'*+.^_`|~-]+\s*=\s*(?:"(?:\\.|[^"\\])*"|[^\s,'"]+))(?:\s*,\s*[A-Za-z0-9!#$%&'*+.^_`|~-]+\s*=\s*(?:"(?:\\.|[^"\\])*"|[^\s,'"]+))*|[A-Za-z0-9._~+/\-]+=*)"#,
            )
                .expect("Invalid regex pattern"),
            kind: CredentialType::Token,
            replace: ReplaceKind::Authorization,
        },
        CredentialPattern {
            regex: Regex::new(r"(?:sk|pk)_(?:live|test)_[A-Za-z0-9]{20,}")
                .expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"sk-ant-[A-Za-z0-9_-]{20,}").expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"sk-[A-Za-z0-9]{20,}").expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"gh[pousr]_[A-Za-z0-9]{36,}").expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"xox[baprs]-[A-Za-z0-9-]{10,}")
                .expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"AKIA[A-Z0-9]{16}").expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"AIza[0-9A-Za-z_-]{35}").expect("Invalid regex pattern"),
            kind: CredentialType::ApiKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"ya29\.[A-Za-z0-9_-]{20,}").expect("Invalid regex pattern"),
            kind: CredentialType::Token,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(r"eyJ[a-zA-Z0-9_-]*\.[a-zA-Z0-9_-]*\.[a-zA-Z0-9_-]*")
                .expect("Invalid regex pattern"),
            kind: CredentialType::Token,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(
                &format!(r"(?s){pem_begin}.*?{pem_end}"),
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::PrivateKey,
            replace: ReplaceKind::Full,
        },
        CredentialPattern {
            regex: Regex::new(
                &format!(r"(?s)-----BEGIN {pgp_block}-----.*?-----END {pgp_block}-----"),
            )
            .expect("Invalid regex pattern"),
            kind: CredentialType::PrivateKey,
            replace: ReplaceKind::Full,
        },
    ]
});

/// Detect likely credentials in source being published, without returning a
/// value or retaining it in the vault. Source code needs narrower assignment
/// matching than transcript redaction to avoid treating variable names as keys.
#[must_use]
pub fn publication_secret_kind(line: &str) -> Option<CredentialType> {
    static PRIVATE_HEADER: LazyLock<Regex> = LazyLock::new(|| {
        let header = [
            "-----BEGIN ",
            "(?:(?:RSA |EC |DSA |OPENSSH )?PRIVATE",
            " KEY|PGP PRIVATE",
            " KEY BLOCK)-----",
        ]
        .concat();
        Regex::new(&header).expect("valid private key header")
    });
    if PRIVATE_HEADER.is_match(line) {
        return Some(CredentialType::PrivateKey);
    }
    static EXTRA_PREFIXES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:github_pat_[A-Za-z0-9_]{40,}|npm_[A-Za-z0-9]{36,}|glpat-[A-Za-z0-9_-]{20,}|sk-proj-[A-Za-z0-9_-]{40,}|AGE-SECRET-KEY-1[A-Z0-9]{40,})")
            .expect("valid publication prefixes")
    });
    if EXTRA_PREFIXES.is_match(line) {
        return Some(CredentialType::Secret);
    }
    // Keep transcript streaming patterns unchanged. Publication also checks
    // short hexadecimal API-key assignments, which need no decimal digit.
    static HEX_KEY_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(api[_-]?key|apikey|secret)(['"\s:=]+)([A-Za-z0-9_-]+)"#)
            .expect("valid hexadecimal key assignment")
    });
    if HEX_KEY_ASSIGNMENT.captures_iter(line).any(|capture| {
        capture.get(3).is_some_and(|value| {
            value.as_str().len() >= 16
                && value.as_str().bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    }) {
        return Some(CredentialType::ApiKey);
    }
    for pattern in CREDENTIAL_PATTERNS.iter() {
        for captures in pattern.regex.captures_iter(line) {
            let index = match pattern.replace {
                ReplaceKind::Full => return Some(pattern.kind),
                ReplaceKind::KeyValue => 3,
                ReplaceKind::Bearer => 1,
                ReplaceKind::Basic | ReplaceKind::Authorization | ReplaceKind::UriUserInfo => 2,
            };
            let Some(value) = captures.get(index).map(|value| value.as_str()) else {
                continue;
            };
            if value.starts_with('$') || value.starts_with("op://") || value.starts_with("{{") {
                continue;
            }
            // Credential assignments can contain hex keys made only of
            // letters; they need neither decimal digits nor base64 entropy.
            if value.len() >= 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Some(pattern.kind);
            }
            // Known provider formats above do not need this heuristic. For
            // generic assignments require a substantial, mixed candidate.
            if value.len() < 16 || !value.bytes().any(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let mut counts = [0usize; 256];
            for byte in value.bytes() {
                counts[usize::from(byte)] += 1;
            }
            let entropy = counts
                .iter()
                .filter(|count| **count > 0)
                .map(|count| {
                    let probability = *count as f64 / value.len() as f64;
                    -probability * probability.log2()
                })
                .sum::<f64>();
            if entropy >= 3.5 {
                return Some(pattern.kind);
            }
        }
    }
    None
}

/// Generate a short unique ID for credential references
fn generate_id() -> String {
    let mut rng = rand::rng();
    let bytes: [u8; 6] = rng.random();
    let mut hex_string = String::with_capacity(12);
    for byte in bytes {
        write!(hex_string, "{:02x}", byte).expect("Writing to string should never fail");
    }
    hex_string
}

fn random_fingerprint_key() -> [u8; 32] {
    rand::rng().random()
}

/// Credential Store - manages secure credential storage
pub struct CredentialStore {
    /// Credentials indexed by ID
    credentials: HashMap<String, StoredCredential>,
    /// Reverse lookup: keyed digest -> reference. Raw credential values are never duplicated.
    value_to_ref: HashMap<[u8; 32], String>,
    /// Per-store key for reverse lookup fingerprints.
    fingerprint_key: Zeroizing<[u8; 32]>,
}

/// Shared, session-scoped credential vault.
///
/// Clones share the same in-memory credentials while independent vaults remain
/// isolated. Inject this into every component that needs to vault or resolve
/// credentials for a session.
#[derive(Clone)]
pub struct CredentialVault(Arc<Mutex<CredentialVaultState>>);

struct CredentialVaultState {
    store: CredentialStore,
    generation: u64,
    initial_references: HashSet<String>,
}

/// The credentials known when provider content was checked. A new credential
/// can make previously harmless plaintext unsafe even without a vault clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CredentialAttestation {
    generation: u64,
    credential_count: usize,
}

impl CredentialVaultState {
    fn attestation(&self) -> CredentialAttestation {
        CredentialAttestation {
            generation: self.generation,
            credential_count: self.store.credentials.len(),
        }
    }
}

impl fmt::Debug for CredentialVault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .store
            .fmt(formatter)
    }
}

impl Default for CredentialVault {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialVault {
    /// Create a new empty, independently scoped credential vault.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(CredentialVaultState {
            store: CredentialStore::new(),
            generation: 0,
            initial_references: HashSet::new(),
        })))
    }

    /// Fork this vault into an independently owned child scope.
    ///
    /// The child keeps the current opaque references and their values, but a
    /// later clear or store operation in either vault cannot affect the other.
    pub fn fork(&self) -> Self {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self(Arc::new(Mutex::new(CredentialVaultState {
            initial_references: state.store.references(),
            store: state.store.fork(),
            generation: state.generation,
        })))
    }

    /// Import child-created credentials and return a mapping from child
    /// references to references usable by this scope. Credentials that were
    /// present when the child was forked are deliberately excluded so a
    /// parent clear cannot be undone by a child finishing later. Import only
    /// occurs while the parent execution generation is still current. The
    /// generation check is performed while holding the parent lock so a
    /// concurrent clear cannot be followed by a stale child repopulating the
    /// newly reset vault.
    pub fn absorb_child_credentials_at_generation(
        &self,
        child: &Self,
        expected_generation: u64,
    ) -> HashMap<String, String> {
        if Arc::ptr_eq(&self.0, &child.0) {
            return HashMap::new();
        }

        let child_credentials = {
            let child_state = child
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            child_state
                .store
                .credentials
                .iter()
                .filter_map(|(id, credential)| {
                    let child_reference =
                        format!("{{{{CRED|{}|{id}}}}}", credential.cred_type.as_str());
                    (!child_state.initial_references.contains(&child_reference)).then(|| {
                        (
                            child_reference,
                            credential.value.to_string(),
                            credential.cred_type,
                        )
                    })
                })
                .collect::<Vec<_>>()
        };

        let mut parent_state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if parent_state.generation != expected_generation {
            return HashMap::new();
        }
        child_credentials
            .into_iter()
            .map(|(child_reference, value, cred_type)| {
                let parent_reference = parent_state.store.store(&value, cred_type);
                (child_reference, parent_reference)
            })
            .collect()
    }

    /// Rewrite canonical credential references using a child-to-parent map.
    pub fn translate_references(input: &str, mappings: &HashMap<String, String>) -> String {
        if mappings.is_empty() {
            return input.to_string();
        }
        let replacements = REFERENCE_PATTERN
            .captures_iter(input)
            .filter_map(|captures| {
                let full_match = captures.get(0)?;
                mappings
                    .get(full_match.as_str())
                    .map(|replacement| (full_match.start(), full_match.end(), replacement.clone()))
            })
            .collect::<Vec<_>>();
        let mut translated = input.to_string();
        for (start, end, replacement) in replacements.into_iter().rev() {
            translated.replace_range(start..end, &replacement);
        }
        translated
    }

    /// Re-key every credential reference in `input` for another vault.
    ///
    /// This preserves the reference boundary when a parent sends a later
    /// control message to a child whose vault was forked before the referenced
    /// credential existed.
    pub fn rekey_references_to(&self, target: &Self, input: &str) -> Result<String, String> {
        if Arc::ptr_eq(&self.0, &target.0) {
            self.attest_provider_text(input).map_err(str::to_owned)?;
            return Ok(input.to_string());
        }

        // Acquire both vaults in a stable order. A clear cannot race between
        // source attestation and importing its value into the child.
        if (Arc::as_ptr(&self.0) as usize) < (Arc::as_ptr(&target.0) as usize) {
            let mut source = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut destination = target
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rekey_references_locked(&mut source, &mut destination, input)
        } else {
            let mut destination = target
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut source = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rekey_references_locked(&mut source, &mut destination, input)
        }
    }

    /// Store a credential and return its opaque reference.
    pub fn store(&self, value: &str, cred_type: CredentialType) -> String {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .store
            .store(value, cred_type)
    }

    /// Capture the current session generation for an execution.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
    }

    /// Resolve all credential references in a string for test assertions.
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_all(&self, input: &str) -> String {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .store
            .resolve_all(input)
    }

    /// Resolve all credential references in JSON for test assertions.
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_in_json(&self, value: &serde_json::Value) -> serde_json::Value {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .store
            .resolve_in_json(value)
    }

    /// Check whether a value contains a canonical credential reference.
    #[must_use]
    pub fn has_references(input: &str) -> bool {
        CredentialStore::has_references(input)
    }

    /// Confirm that every reference-like span in provider-bound text belongs
    /// to this live vault. A string with the right spelling is not authority.
    pub(crate) fn attest_provider_text(
        &self,
        text: &str,
    ) -> Result<CredentialAttestation, &'static str> {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attest_provider_text_with_store(&state.store, text)?;
        Ok(state.attestation())
    }

    /// Protocol identifiers are not prose: a one-character password inside
    /// a longer identifier is an incidental spelling overlap. Exact values,
    /// standalone characters, longer credentials and unowned references still
    /// fail. Content values retain the stricter full substring check.
    pub(crate) fn attest_provider_identifier(
        &self,
        text: &str,
    ) -> Result<CredentialAttestation, &'static str> {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attest_provider_identifier_with_store(&state.store, text)?;
        Ok(state.attestation())
    }

    /// Check JSON before serialization can escape credential bytes. Object
    /// keys are provider content too, even though vault_in_json leaves them
    /// intact to preserve the schema.
    pub(crate) fn attest_provider_json(
        &self,
        value: &serde_json::Value,
    ) -> Result<CredentialAttestation, &'static str> {
        fn visit(store: &CredentialStore, value: &serde_json::Value) -> Result<(), &'static str> {
            match value {
                serde_json::Value::String(text) => {
                    attest_provider_text_with_store(store, text)?;
                }
                serde_json::Value::Array(values) => {
                    for value in values {
                        visit(store, value)?;
                    }
                }
                serde_json::Value::Object(entries) => {
                    for (key, value) in entries {
                        attest_provider_identifier_with_store(store, key)?;
                        visit(store, value)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        visit(&state.store, value)?;
        Ok(state.attestation())
    }

    /// A provider attestation expires on either a clear or discovery of a new
    /// credential. Execution generations remain clear-only for tool output.
    pub(crate) fn has_attestation(&self, attestation: CredentialAttestation) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .attestation()
            == attestation
    }

    /// A prepared provider payload is invalid after its vault is cleared.
    pub fn has_generation(&self, generation: u64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
            == generation
    }

    /// Vault credentials in a plain text value.
    pub fn vault_in_text(&self, value: &str) -> String {
        self.vault_provider_text(value, None)
    }

    pub(crate) fn vault_provider_text(
        &self,
        value: &str,
        misses: Option<&mut PatternMisses>,
    ) -> String {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        vault_scanned_text(&mut state.store, value, misses)
    }

    /// Vault credentials only when the execution still belongs to this session.
    ///
    /// Stale output is redacted rather than stored so a cleared vault cannot be
    /// repopulated by an execution that began under an earlier generation.
    pub fn vault_in_text_at_generation(&self, generation: u64, value: &str) -> String {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.generation == generation {
            vault_credentials_in_string(&mut state.store, value)
        } else {
            redact_credentials_in_string(value)
        }
    }

    /// Vault credentials in a JSON value.
    pub fn vault_in_json(&self, value: &serde_json::Value) -> serde_json::Value {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        vault_credentials_in_json(&mut state.store, value)
    }

    /// Vault JSON credentials only if the execution generation remains active.
    pub fn vault_in_json_at_generation(
        &self,
        generation: u64,
        value: &serde_json::Value,
    ) -> serde_json::Value {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.generation == generation {
            vault_credentials_in_json(&mut state.store, value)
        } else {
            redact_credentials_in_json(value)
        }
    }

    /// Clear and zeroize all credentials in this vault.
    pub fn clear(&self) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.store.clear();
        state.generation = state.generation.wrapping_add(1);
        state.initial_references.clear();
    }

    /// Get credential statistics for this vault.
    #[must_use]
    pub fn stats(&self) -> CredentialStats {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .store
            .stats()
    }
}

fn rekey_references_locked(
    source: &mut CredentialVaultState,
    destination: &mut CredentialVaultState,
    input: &str,
) -> Result<String, String> {
    attest_provider_text_with_store(&source.store, input).map_err(str::to_owned)?;
    let mut translated = String::with_capacity(input.len());
    let mut cursor = 0;
    for captures in REFERENCE_PATTERN.captures_iter(input) {
        let whole = captures
            .get(0)
            .expect("credential reference match must include the whole token");
        let id = captures
            .get(2)
            .expect("credential reference match must include an id")
            .as_str();
        let credential = source.store.credentials.get_mut(id).ok_or_else(|| {
            "credential reference is unavailable in the current parent session".to_string()
        })?;
        credential.resolve_count = credential.resolve_count.saturating_add(1);
        translated.push_str(&input[cursor..whole.start()]);
        translated.push_str(
            &destination
                .store
                .store(&credential.value, credential.cred_type),
        );
        cursor = whole.end();
    }
    translated.push_str(&input[cursor..]);
    Ok(translated)
}

fn attest_provider_text_with_store(
    store: &CredentialStore,
    text: &str,
) -> Result<(), &'static str> {
    let references = store.references();
    for (start, end) in credential_reference_like_ranges(text) {
        if !references.contains(&text[start..end]) {
            return Err("provider content contains an unowned credential reference");
        }
    }
    if store.vault_known_values(text, &[]) != text {
        return Err("provider content contains a plaintext vaulted credential");
    }
    Ok(())
}

fn attest_provider_identifier_with_store(
    store: &CredentialStore,
    text: &str,
) -> Result<(), &'static str> {
    let references = store.references();
    for (start, end) in credential_reference_like_ranges(text) {
        if !references.contains(&text[start..end]) {
            return Err("provider identifier contains an unowned credential reference");
        }
    }
    let protected = REFERENCE_PATTERN
        .find_iter(text)
        .map(|reference| (reference.start(), reference.end()))
        .collect::<Vec<_>>();
    for credential in store.credentials.values() {
        let value = credential.value.as_str();
        if value.is_empty() {
            continue;
        }
        for (start, _) in text.match_indices(value) {
            let end = start + value.len();
            if protected
                .iter()
                .any(|(left, right)| start >= *left && end <= *right)
            {
                continue;
            }
            let single_character = value.chars().count() == 1;
            let within_word = text[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
                || text[end..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric);
            if !single_character || !within_word {
                return Err("provider identifier contains a plaintext vaulted credential");
            }
        }
    }
    Ok(())
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialStore")
            .field("credential_count", &self.credentials.len())
            .finish()
    }
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore {
    /// Create a new empty credential store
    #[must_use]
    pub fn new() -> Self {
        Self {
            credentials: HashMap::new(),
            value_to_ref: HashMap::new(),
            fingerprint_key: Zeroizing::new(random_fingerprint_key()),
        }
    }

    fn fork(&self) -> Self {
        Self {
            credentials: self.credentials.clone(),
            value_to_ref: self.value_to_ref.clone(),
            fingerprint_key: self.fingerprint_key.clone(),
        }
    }

    fn references(&self) -> HashSet<String> {
        self.credentials
            .iter()
            .flat_map(|(id, credential)| {
                let kind = credential.cred_type.as_str();
                [
                    format!("{{{{CRED|{kind}|{id}}}}}"),
                    format!("{{{{CRED:{kind}:{id}}}}}"),
                ]
            })
            .collect()
    }

    fn canonicalize_references(&self, text: &str) -> String {
        REFERENCE_PATTERN
            .replace_all(text, |captures: &Captures<'_>| {
                let matched = captures.get(0).expect("reference has full match").as_str();
                let kind = captures.get(1).expect("reference has kind").as_str();
                let id = captures.get(2).expect("reference has id").as_str();
                if is_well_formed_reference(matched, kind, id)
                    && self
                        .credentials
                        .get(id)
                        .is_some_and(|stored| stored.cred_type.as_str() == kind)
                {
                    format!("{{{{CRED|{kind}|{id}}}}}")
                } else {
                    matched.to_owned()
                }
            })
            .into_owned()
    }

    fn fingerprint(&self, value: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(*self.fingerprint_key);
        hasher.update(value.as_bytes());
        hasher.finalize().into()
    }

    /// Store a credential and return a reference token
    ///
    /// If the same credential value is stored multiple times, the same
    /// reference is returned (deduplication).
    ///
    /// # Arguments
    ///
    /// * `value` - The raw credential value
    /// * `cred_type` - The type of credential
    ///
    /// # Returns
    ///
    /// A reference token like `{{CRED|api_key|a1b2c3d4e5f6}}`
    pub fn store(&mut self, value: &str, cred_type: CredentialType) -> String {
        // Check if we already have this value stored
        let fingerprint = self.fingerprint(value);
        if let Some(existing_ref) = self.value_to_ref.get(&fingerprint) {
            return existing_ref.clone();
        }

        // Generate a new reference
        let id = generate_id();
        let reference = format!("{{{{CRED|{}|{}}}}}", cred_type.as_str(), id);

        // Store the credential
        self.credentials.insert(
            id,
            StoredCredential {
                value: Zeroizing::new(value.to_string()),
                cred_type,
                resolve_count: 0,
            },
        );
        self.value_to_ref.insert(fingerprint, reference.clone());

        reference
    }

    /// Resolve a single reference token to its original value
    ///
    /// # Arguments
    ///
    /// * `reference` - A reference token like `{{CRED:api_key:a1b2c3d4e5f6}}`
    ///
    /// # Returns
    ///
    /// The original credential value, or None if not found
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve(&mut self, reference: &str) -> Option<String> {
        let caps = REFERENCE_PATTERN.captures(reference)?;
        let whole = caps.get(0)?.as_str();
        let kind = caps.get(1)?.as_str();
        let id = caps.get(2)?.as_str();
        if whole != reference || !is_well_formed_reference(whole, kind, id) {
            return None;
        }
        let credential = self.credentials.get_mut(id)?;
        if credential.cred_type.as_str() != kind {
            return None;
        }
        credential.resolve_count += 1;
        Some(credential.value.to_string())
    }

    /// Resolve all credential references in a string
    ///
    /// # Arguments
    ///
    /// * `input` - String potentially containing credential references
    ///
    /// # Returns
    ///
    /// String with all references replaced with actual values
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_all(&mut self, input: &str) -> String {
        let mut result = String::with_capacity(input.len());
        let mut cursor = 0;
        for captures in REFERENCE_PATTERN.captures_iter(input) {
            let whole = captures.get(0).expect("reference has full match");
            let kind = captures.get(1).expect("reference has kind").as_str();
            let id = captures.get(2).expect("reference has id").as_str();
            result.push_str(&input[cursor..whole.start()]);
            if is_well_formed_reference(whole.as_str(), kind, id) {
                if let Some(credential) = self
                    .credentials
                    .get_mut(id)
                    .filter(|credential| credential.cred_type.as_str() == kind)
                {
                    credential.resolve_count = credential.resolve_count.saturating_add(1);
                    result.push_str(&credential.value);
                } else {
                    result.push_str(whole.as_str());
                }
            } else {
                result.push_str(whole.as_str());
            }
            cursor = whole.end();
        }
        result.push_str(&input[cursor..]);
        result
    }

    /// Recursively resolve all credential references in a JSON value
    ///
    /// # Arguments
    ///
    /// * `value` - JSON value potentially containing credential references
    ///
    /// # Returns
    ///
    /// New JSON value with all references resolved
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_in_json(&mut self, value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::String(s) => serde_json::Value::String(self.resolve_all(s)),
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(|v| self.resolve_in_json(v)).collect())
            }
            serde_json::Value::Object(map) => {
                let new_map: serde_json::Map<String, serde_json::Value> = map
                    .iter()
                    .map(|(k, v)| (k.clone(), self.resolve_in_json(v)))
                    .collect();
                serde_json::Value::Object(new_map)
            }
            // Other types pass through unchanged
            _ => value.clone(),
        }
    }

    /// Check if a string contains any credential references
    #[must_use]
    pub fn has_references(input: &str) -> bool {
        REFERENCE_PATTERN.is_match(input)
    }

    /// Get the number of stored credentials
    #[must_use]
    pub fn len(&self) -> usize {
        self.credentials.len()
    }

    /// Check if the store is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty()
    }

    fn vault_known_values(&self, input: &str, protected_ranges: &[(usize, usize)]) -> String {
        // Nothing can be replaced unless a stored value occurs literally.
        // Keep the existing overlap and reference checks for every possible hit.
        if !self
            .credentials
            .values()
            .any(|credential| input.contains(credential.value.as_str()))
        {
            return input.to_owned();
        }

        let mut replacements = self
            .credentials
            .iter()
            .filter_map(|(id, credential)| {
                let value = credential.value.to_string();
                (!value.is_empty()).then(|| {
                    let reference = format!("{{{{CRED|{}|{id}}}}}", credential.cred_type.as_str());
                    (value, reference)
                })
            })
            .collect::<Vec<_>>();
        replacements.sort_by(
            |(left_value, left_reference), (right_value, right_reference)| {
                right_value
                    .len()
                    .cmp(&left_value.len())
                    .then_with(|| left_value.cmp(right_value))
                    .then_with(|| left_reference.cmp(right_reference))
            },
        );

        let replace_segment = |segment: &str| {
            let mut output = String::with_capacity(segment.len());
            let mut cursor = 0;
            while cursor < segment.len() {
                if let Some((value, reference)) = replacements
                    .iter()
                    .find(|(value, _)| segment[cursor..].starts_with(value))
                {
                    output.push_str(reference);
                    cursor += value.len();
                } else {
                    let character = segment[cursor..]
                        .chars()
                        .next()
                        .expect("cursor remains on a UTF-8 character boundary");
                    output.push(character);
                    cursor += character.len_utf8();
                }
            }
            output
        };
        let mut ranges = REFERENCE_PATTERN
            .find_iter(input)
            .map(|reference| (reference.start(), reference.end()))
            .collect::<Vec<_>>();
        ranges.extend_from_slice(protected_ranges);
        ranges.sort_unstable_by_key(|(start, end)| (*start, *end));
        let mut merged_ranges = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            if start >= end {
                continue;
            }
            if let Some((_, previous_end)) = merged_ranges.last_mut() {
                if start <= *previous_end {
                    *previous_end = (*previous_end).max(end);
                    continue;
                }
            }
            merged_ranges.push((start, end));
        }
        let ranges = merged_ranges;
        if ranges.is_empty() {
            return replace_segment(input);
        }

        let mut output = String::with_capacity(input.len());
        let mut cursor = 0;
        for (start, end) in ranges {
            output.push_str(&replace_segment(&input[cursor..start]));
            output.push_str(&input[start..end]);
            cursor = end;
        }
        output.push_str(&replace_segment(&input[cursor..]));
        output
    }

    /// Clear all stored credentials
    pub fn clear(&mut self) {
        for credential in self.credentials.values_mut() {
            credential.value.zeroize();
        }
        self.credentials.clear();
        self.value_to_ref.clear();
        self.fingerprint_key.zeroize();
        self.fingerprint_key = Zeroizing::new(random_fingerprint_key());
    }

    /// Get statistics about stored credentials
    #[must_use]
    pub fn stats(&self) -> CredentialStats {
        let mut types: HashMap<CredentialType, usize> = HashMap::new();
        let mut total_resolves: u32 = 0;

        for cred in self.credentials.values() {
            *types.entry(cred.cred_type).or_insert(0) += 1;
            total_resolves += cred.resolve_count;
        }

        CredentialStats {
            count: self.credentials.len(),
            types,
            total_resolves,
        }
    }
}

fn vault_credentials_in_string(store: &mut CredentialStore, input: &str) -> String {
    vault_scanned_text(store, input, None)
}

fn vault_scanned_text(
    store: &mut CredentialStore,
    input: &str,
    misses: Option<&mut PatternMisses>,
) -> String {
    // Protect full pattern matches while replacing already-known values. This
    // keeps a known value such as `word` from corrupting the `password` label
    // before the original segment is scanned for a newly discovered secret.
    // Only the immutable pattern set can be memoized. Config or later
    // results may have introduced a known value in the very same text.
    let reused = misses.as_ref().is_some_and(|cache| cache.contains(input));
    let protected_ranges = if reused {
        Vec::new()
    } else {
        CREDENTIAL_PATTERNS
            .iter()
            .flat_map(|pattern| {
                pattern
                    .regex
                    .find_iter(input)
                    .map(|matched| (matched.start(), matched.end()))
            })
            .collect::<Vec<_>>()
    };
    let mut output = store.vault_known_values(input, &protected_ranges);

    // The range pass already tried every pattern. Only reuse that negative
    // result when the replacement pass would see exactly the same bytes:
    // known values can change the text and references are masked before
    // matching (and may need canonicalization).
    if protected_ranges.is_empty() && output == input && !CredentialStore::has_references(input) {
        if let Some(cache) = misses.filter(|_| !reused) {
            cache.remember(input);
        }
        return output;
    }

    let ordered_patterns = CREDENTIAL_PATTERNS
        .iter()
        .filter(|pattern| {
            matches!(
                pattern.replace,
                ReplaceKind::Basic | ReplaceKind::Authorization
            )
        })
        .chain(CREDENTIAL_PATTERNS.iter().filter(|pattern| {
            !matches!(
                pattern.replace,
                ReplaceKind::Basic | ReplaceKind::Authorization
            )
        }));
    for pattern in ordered_patterns {
        output = vault_pattern_preserving_references(store, &output, pattern);
    }

    // Provider attestation rejects a known value anywhere outside a
    // reference. The protected first pass leaves known values inside pattern
    // matches but outside their secret capture (a URL user equal to its
    // password, a label beside a value), so finish with the unprotected pass
    // that attestation checks. Vaulted text must always attest; otherwise the
    // turn ends with an unrecoverable error.
    let output = store.canonicalize_references(&output);
    store.vault_known_values(&output, &[])
}

/// Reject source-language placeholders and type expressions before they can
/// become vault entries. A stored short literal would also replace unrelated
/// occurrences of that literal in every later tool result.
fn is_credential_candidate(value: &str, replace: ReplaceKind) -> bool {
    if !matches!(replace, ReplaceKind::KeyValue) {
        return true;
    }
    let value = value.trim_matches(['\'', '"']);
    if [
        "none",
        "null",
        "nil",
        "undefined",
        "true",
        "false",
        "string",
        "str",
        "bool",
        "usize",
        "isize",
        "i32",
        "i64",
        "u32",
        "u64",
    ]
    .iter()
    .any(|sentinel| value.eq_ignore_ascii_case(sentinel))
    {
        return false;
    }
    if value == "std::string::String" || value == "Some(" {
        return false;
    }
    !["Option<", "Result<", "Vec<", "List<", "Optional<"]
        .iter()
        .any(|prefix| {
            value
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                && value.trim_end_matches(',').ends_with('>')
                && value
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "_<>,: ".contains(ch))
        })
}

fn vault_pattern_preserving_references(
    store: &mut CredentialStore,
    input: &str,
    pattern: &CredentialPattern,
) -> String {
    let mut shadow = input.as_bytes().to_vec();
    let reference_ranges: Vec<_> = REFERENCE_PATTERN
        .find_iter(input)
        .map(|reference| (reference.start(), reference.end()))
        .collect();
    for &(start, end) in &reference_ranges {
        shadow[start..end].fill(b'{');
    }
    let shadow = std::str::from_utf8(&shadow).expect("credential references are ASCII");

    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut reference_cursor = 0;
    for captures in pattern.regex.captures_iter(shadow) {
        let Some(full_match) = captures.get(0) else {
            continue;
        };
        while reference_cursor < reference_ranges.len()
            && reference_ranges[reference_cursor].1 <= full_match.start()
        {
            reference_cursor += 1;
        }
        let secret_capture = match pattern.replace {
            ReplaceKind::Full => 0,
            ReplaceKind::Bearer => 1,
            ReplaceKind::Basic | ReplaceKind::Authorization => 2,
            ReplaceKind::KeyValue => 3,
            ReplaceKind::UriUserInfo => 2,
        };
        let Some(secret) = captures.get(secret_capture) else {
            continue;
        };
        if !is_credential_candidate(&input[secret.start()..secret.end()], pattern.replace) {
            continue;
        }
        let secret_overlaps_reference = reference_cursor < reference_ranges.len()
            && reference_ranges[reference_cursor].0 < secret.end()
            && reference_ranges[reference_cursor].1 > secret.start();
        if secret_overlaps_reference {
            output.push_str(&input[cursor..secret.start()]);
            let mut segment_cursor = secret.start();
            let mut overlap_cursor = reference_cursor;
            while overlap_cursor < reference_ranges.len()
                && reference_ranges[overlap_cursor].0 < secret.end()
            {
                let (start, end) = reference_ranges[overlap_cursor];
                if end > secret.start() {
                    if segment_cursor < start {
                        output.push_str(&store.store(&input[segment_cursor..start], pattern.kind));
                    }
                    output.push_str(&input[start..end]);
                    segment_cursor = end;
                }
                overlap_cursor += 1;
            }
            if segment_cursor < secret.end() {
                output.push_str(&store.store(&input[segment_cursor..secret.end()], pattern.kind));
            }
            output.push_str(&input[secret.end()..full_match.end()]);
            cursor = full_match.end();
            continue;
        }
        output.push_str(&input[cursor..full_match.start()]);
        match pattern.replace {
            ReplaceKind::Full => {
                output
                    .push_str(&store.store(capture_from_input(input, &captures, 0), pattern.kind));
            }
            ReplaceKind::Bearer => {
                let reference = store.store(capture_from_input(input, &captures, 1), pattern.kind);
                output.push_str("Bearer ");
                output.push_str(&reference);
            }
            ReplaceKind::Basic | ReplaceKind::Authorization => {
                let reference = store.store(capture_from_input(input, &captures, 2), pattern.kind);
                output.push_str(capture_from_input(input, &captures, 1));
                output.push_str(&reference);
            }
            ReplaceKind::KeyValue => {
                let reference = store.store(capture_from_input(input, &captures, 3), pattern.kind);
                output.push_str(capture_from_input(input, &captures, 1));
                output.push_str(capture_from_input(input, &captures, 2));
                output.push_str(&reference);
            }
            ReplaceKind::UriUserInfo => {
                let reference = store.store(capture_from_input(input, &captures, 2), pattern.kind);
                output.push_str(capture_from_input(input, &captures, 1));
                output.push_str(&reference);
                output.push_str(capture_from_input(input, &captures, 3));
            }
        }
        cursor = full_match.end();
    }
    output.push_str(&input[cursor..]);
    output
}

fn capture_from_input<'a>(input: &'a str, captures: &Captures<'_>, index: usize) -> &'a str {
    captures
        .get(index)
        .map_or("", |capture| &input[capture.start()..capture.end()])
}

fn vault_credentials_in_json(
    store: &mut CredentialStore,
    value: &serde_json::Value,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(value) => {
            serde_json::Value::String(vault_credentials_in_string(store, value))
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .iter()
                .map(|value| vault_credentials_in_json(store, value))
                .collect(),
        ),
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), vault_credentials_in_json(store, value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Replace credentials in an arbitrary JSON value with stable, non-reversible masks.
///
/// Portable session exports use this instead of the in-memory credential vault because
/// exported files must never contain references that require process-local state.
#[must_use]
pub fn redact_credentials_in_json(value: &serde_json::Value) -> serde_json::Value {
    redact_credentials_in_json_with_mode(value, false, true, StringRedactionContext::Opaque)
}

/// Replace raw credentials while retaining valid references to the active in-memory vault.
///
/// Hosted transcripts remain attached to their live session vault, unlike portable exports.
#[must_use]
pub fn redact_credentials_in_json_preserving_references(
    value: &serde_json::Value,
) -> serde_json::Value {
    redact_credentials_in_json_with_mode(value, true, false, StringRedactionContext::Opaque)
}

/// Redact tool arguments while preserving shell syntax only where the tool contract proves it.
///
/// An arbitrary tool may call an opaque payload `command`, so the field name alone is not
/// sufficient evidence that shell tokenization applies.
#[must_use]
pub fn redact_tool_arguments_preserving_references(
    tool: &str,
    value: &serde_json::Value,
) -> serde_json::Value {
    let serde_json::Value::Object(values) = value else {
        return redact_credentials_in_json_preserving_references(value);
    };
    let is_bash = tool.eq_ignore_ascii_case("bash");
    serde_json::Value::Object(
        values
            .iter()
            .map(|(key, value)| {
                let context = if is_bash && key == "command" && value.is_string() {
                    StringRedactionContext::Shell
                } else {
                    StringRedactionContext::Opaque
                };
                (
                    key.clone(),
                    redact_credentials_in_json_with_mode(value, true, false, context),
                )
            })
            .collect(),
    )
}

fn redact_credentials_in_json_with_mode(
    value: &serde_json::Value,
    preserve_references: bool,
    redact_bare_bearer: bool,
    context: StringRedactionContext,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(value) => {
            serde_json::Value::String(redact_credentials_in_string_with_mode(
                value,
                preserve_references,
                redact_bare_bearer,
                context,
            ))
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .iter()
                .map(|value| {
                    redact_credentials_in_json_with_mode(
                        value,
                        preserve_references,
                        redact_bare_bearer,
                        StringRedactionContext::Opaque,
                    )
                })
                .collect(),
        ),
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        redact_credentials_in_json_with_mode(
                            value,
                            preserve_references,
                            redact_bare_bearer,
                            StringRedactionContext::Opaque,
                        ),
                    )
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn redact_credentials_in_string(input: &str) -> String {
    redact_credentials_in_string_with_mode(input, false, true, StringRedactionContext::Opaque)
}

fn redact_credentials_in_string_with_mode(
    input: &str,
    preserve_references: bool,
    redact_bare_bearer: bool,
    context: StringRedactionContext,
) -> String {
    let mut output = input.to_string();
    for pattern in CREDENTIAL_PATTERNS.iter() {
        if matches!(pattern.replace, ReplaceKind::Bearer) && !redact_bare_bearer {
            continue;
        }
        output = redact_pattern(&output, pattern, preserve_references, context);
    }
    redact_credential_references(&output, preserve_references)
}

fn redact_pattern(
    input: &str,
    pattern: &CredentialPattern,
    preserve_references: bool,
    context: StringRedactionContext,
) -> String {
    redact_pattern_with_reference_checks(input, pattern, preserve_references, context).0
}

fn redact_pattern_with_reference_checks(
    input: &str,
    pattern: &CredentialPattern,
    preserve_references: bool,
    context: StringRedactionContext,
) -> (String, usize, usize, usize) {
    let mut shadow = input.as_bytes().to_vec();
    let reference_ranges = credential_reference_like_ranges(input);
    for &(start, end) in &reference_ranges {
        shadow[start..end].fill(b'A');
    }
    let shadow = std::str::from_utf8(&shadow).expect("credential references are ASCII");
    let mask = format!("[REDACTED:{}:portable-export]", pattern.kind.as_str());
    let secret_capture = match pattern.replace {
        ReplaceKind::Full => 0,
        ReplaceKind::Bearer => 1,
        ReplaceKind::Basic | ReplaceKind::Authorization => 2,
        ReplaceKind::KeyValue => 3,
        ReplaceKind::UriUserInfo => 2,
    };

    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut reference_cursor = 0;
    let mut reference_checks = 0;
    let mut quote_scan_cursor = 0;
    let mut quote_scan_bytes = 0;
    let mut credential_scan_bytes = 0;
    let mut quote = None;
    let mut preceding_backslashes = 0;
    let mut previous_unescaped_dollar = false;
    for captures in pattern.regex.captures_iter(shadow) {
        let Some(secret) = captures.get(secret_capture) else {
            continue;
        };
        if secret.start() < cursor {
            continue;
        }
        let initial_quote = if matches!(context, StringRedactionContext::Shell) {
            quote_scan_bytes += secret.start().saturating_sub(quote_scan_cursor);
            advance_shell_quote_state(
                input,
                &mut quote_scan_cursor,
                secret.start(),
                &mut quote,
                &mut preceding_backslashes,
                &mut previous_unescaped_dollar,
            );
            quote
        } else {
            None
        };
        let candidate_end = match (pattern.replace, context) {
            (ReplaceKind::KeyValue, StringRedactionContext::Shell) => {
                shell_credential_end(input, secret.start(), initial_quote)
            }
            (ReplaceKind::KeyValue, StringRedactionContext::Opaque) => input.len(),
            _ => secret.end(),
        };
        if matches!(
            (pattern.replace, context),
            (ReplaceKind::KeyValue, StringRedactionContext::Shell)
        ) {
            credential_scan_bytes += candidate_end.saturating_sub(secret.start());
        }
        let (secret_start, secret_end, checks) = expand_reference_overlapping_secret(
            input,
            &reference_ranges,
            &mut reference_cursor,
            secret.start(),
            candidate_end,
            pattern.replace,
        );
        reference_checks += checks;
        if secret_end <= cursor {
            continue;
        }
        let secret_start = secret_start.max(cursor);
        output.push_str(&input[cursor..secret_start]);
        if matches!(
            (pattern.replace, context),
            (ReplaceKind::KeyValue, StringRedactionContext::Shell)
        ) {
            output.push_str(&redact_shell_credential(
                &input[secret_start..secret_end],
                initial_quote,
                &mask,
                preserve_references,
            ));
        } else {
            output.push_str(&redact_secret(
                &input[secret_start..secret_end],
                &mask,
                preserve_references,
            ));
        }
        cursor = secret_end;
    }
    output.push_str(&input[cursor..]);
    (
        output,
        reference_checks,
        quote_scan_bytes,
        credential_scan_bytes,
    )
}

fn advance_shell_quote_state(
    input: &str,
    cursor: &mut usize,
    end: usize,
    quote: &mut Option<ShellQuote>,
    preceding_backslashes: &mut usize,
    previous_unescaped_dollar: &mut bool,
) {
    for character in input[*cursor..end].chars() {
        let escaped = *preceding_backslashes % 2 == 1;
        if is_shell_syntax_quote(*quote, character, escaped) {
            *quote = if quote.is_some() {
                None
            } else {
                Some(opened_shell_quote(character, *previous_unescaped_dollar))
            };
        }
        // Bash consumes adjacent unescaped dollars as `$$` expansions. Only an
        // unmatched final dollar can introduce an ANSI-C `$'...'` quote.
        *previous_unescaped_dollar =
            character == '$' && !escaped && quote.is_none() && !*previous_unescaped_dollar;
        if character == '\\' {
            *preceding_backslashes += 1;
        } else {
            *preceding_backslashes = 0;
        }
    }
    *cursor = end;
}

fn opened_shell_quote(character: char, previous_unescaped_dollar: bool) -> ShellQuote {
    match character {
        '\'' if previous_unescaped_dollar => ShellQuote::AnsiCSingle,
        '\'' => ShellQuote::Single,
        '"' => ShellQuote::Double,
        '`' => ShellQuote::Backtick,
        _ => unreachable!("only shell quote characters can open quote state"),
    }
}

fn is_shell_syntax_quote(quote: Option<ShellQuote>, character: char, escaped: bool) -> bool {
    match quote {
        Some(ShellQuote::Single) => character == '\'',
        Some(ShellQuote::AnsiCSingle) => character == '\'' && !escaped,
        Some(ShellQuote::Double) => character == '"' && !escaped,
        Some(ShellQuote::Backtick) => character == '`' && !escaped,
        None => matches!(character, '\'' | '"' | '`') && !escaped,
    }
}

fn shell_credential_end(input: &str, start: usize, initial_quote: Option<ShellQuote>) -> usize {
    let mut quote = initial_quote;
    let mut preceding_backslashes = 0;
    let mut parenthesis_depth = 0;
    let mut previous_unescaped_dollar = false;
    for (offset, character) in input[start..].char_indices() {
        let escaped = preceding_backslashes % 2 == 1;
        if quote.is_none() && !escaped {
            if character == '('
                && (parenthesis_depth > 0 || offset == 0 || previous_unescaped_dollar)
            {
                parenthesis_depth += 1;
            } else if character == ')' && parenthesis_depth > 0 {
                parenthesis_depth -= 1;
            }
        }
        if quote.is_none()
            && !escaped
            && parenthesis_depth == 0
            && (character.is_whitespace()
                || matches!(character, ';' | '|' | '&' | '<' | '>' | '(' | ')'))
        {
            return start + offset;
        }
        if is_shell_syntax_quote(quote, character, escaped) {
            quote = if quote.is_some() {
                None
            } else {
                Some(opened_shell_quote(character, previous_unescaped_dollar))
            };
        }
        previous_unescaped_dollar =
            character == '$' && !escaped && quote.is_none() && !previous_unescaped_dollar;
        if character == '\\' {
            preceding_backslashes += 1;
        } else {
            preceding_backslashes = 0;
        }
    }
    input.len()
}

fn redact_shell_credential(
    input: &str,
    initial_quote: Option<ShellQuote>,
    mask: &str,
    preserve_references: bool,
) -> String {
    let mut output = String::with_capacity(input.len());
    let mut quote = initial_quote;
    let mut cursor = 0;
    let mut preceding_backslashes = 0;
    let mut previous_unescaped_dollar = false;

    for (offset, character) in input.char_indices() {
        let escaped = preceding_backslashes % 2 == 1;
        let is_syntax_quote = is_shell_syntax_quote(quote, character, escaped);
        if is_syntax_quote {
            if offset > cursor {
                output.push_str(&redact_secret(
                    &input[cursor..offset],
                    mask,
                    preserve_references,
                ));
            }
            output.push(character);
            cursor = offset + character.len_utf8();
            quote = if quote.is_some() {
                None
            } else {
                Some(opened_shell_quote(character, previous_unescaped_dollar))
            };
        }
        previous_unescaped_dollar =
            character == '$' && !escaped && quote.is_none() && !previous_unescaped_dollar;
        if character == '\\' {
            preceding_backslashes += 1;
        } else {
            preceding_backslashes = 0;
        }
    }
    if cursor < input.len() {
        output.push_str(&redact_secret(&input[cursor..], mask, preserve_references));
    }
    output
}

fn expand_reference_overlapping_secret(
    input: &str,
    reference_ranges: &[(usize, usize)],
    reference_cursor: &mut usize,
    start: usize,
    end: usize,
    replace: ReplaceKind,
) -> (usize, usize, usize) {
    let mut expanded_start = start;
    let mut expanded_end = end;
    let mut overlaps_reference = false;
    let mut reference_checks = 0;

    while *reference_cursor < reference_ranges.len()
        && reference_ranges[*reference_cursor].1 <= start
    {
        reference_checks += 1;
        *reference_cursor += 1;
    }

    let mut scan = *reference_cursor;
    while scan < reference_ranges.len() {
        reference_checks += 1;
        let (reference_start, reference_end) = reference_ranges[scan];
        if reference_start >= end {
            break;
        }
        if start < reference_end && end > reference_start {
            overlaps_reference = true;
            expanded_start = expanded_start.min(reference_start);
            expanded_end = expanded_end.max(reference_end);
        }
        scan += 1;
    }

    if overlaps_reference {
        loop {
            expanded_end += input[expanded_end..]
                .char_indices()
                .take_while(|(_, character)| credential_value_continues(*character, replace))
                .map(|(_, character)| character.len_utf8())
                .sum::<usize>();

            while scan < reference_ranges.len()
                && reference_ranges[scan].0 < expanded_end
                && reference_ranges[scan].1 <= expanded_end
            {
                reference_checks += 1;
                scan += 1;
            }
            if scan >= reference_ranges.len() {
                break;
            }
            reference_checks += 1;
            let (reference_start, reference_end) = reference_ranges[scan];
            if reference_start != expanded_end {
                break;
            }
            expanded_end = reference_end;
            scan += 1;
        }
    }

    *reference_cursor = (*reference_cursor).max(scan);
    (expanded_start, expanded_end, reference_checks)
}

fn credential_value_continues(character: char, replace: ReplaceKind) -> bool {
    match replace {
        ReplaceKind::Full => false,
        ReplaceKind::Bearer => {
            character.is_ascii_alphanumeric()
                || matches!(character, '.' | '_' | '~' | '+' | '/' | '-' | '=')
        }
        ReplaceKind::Basic => {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=')
        }
        ReplaceKind::Authorization => {
            character.is_ascii_alphanumeric()
                || matches!(character, '.' | '_' | '~' | '+' | '/' | '-' | '=')
        }
        ReplaceKind::KeyValue => {
            !character.is_whitespace()
                && !matches!(character, '\'' | '"' | ',' | ';' | '}' | '{' | '[' | ']')
        }
        ReplaceKind::UriUserInfo => character != '@' && !character.is_whitespace(),
    }
}

fn redact_secret(input: &str, mask: &str, preserve_references: bool) -> String {
    if !preserve_references {
        return mask.to_string();
    }

    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    for reference in REFERENCE_PATTERN.find_iter(input) {
        if reference.start() > cursor {
            output.push_str(mask);
        }
        output.push_str(reference.as_str());
        cursor = reference.end();
    }
    if cursor < input.len() {
        output.push_str(mask);
    }
    output
}

/// Statistics about stored credentials
#[derive(Debug, Clone)]
pub struct CredentialStats {
    /// Total number of stored credentials
    pub count: usize,
    /// Count by credential type
    pub types: HashMap<CredentialType, usize>,
    /// Total number of times credentials have been resolved
    pub total_resolves: u32,
}

#[cfg(test)]
mod tests;
