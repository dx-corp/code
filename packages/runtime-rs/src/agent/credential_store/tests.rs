use super::*;
use serde_json::json;

#[test]
fn pattern_free_text_still_tracks_known_values_and_legacy_references() {
    let vault = CredentialVault::new();
    let text = "read λ/sample.rs twice";
    assert_eq!(vault.vault_in_text(text), text);
    let reference = vault.store("λ/sample", CredentialType::Secret);
    assert_eq!(vault.vault_in_text("read sample.rs"), "read sample.rs");
    let expected = format!("read {reference}.rs twice");
    assert_eq!(vault.vault_in_text(text), expected);
    let legacy = expected.replace('|', ":");
    assert_eq!(vault.vault_in_text(&legacy), expected);
    vault.clear();
    assert_eq!(vault.vault_in_text(text), text);
    assert!(vault.attest_provider_text(&legacy).is_err());
}

#[test]
fn source_literals_and_types_never_enter_the_vault() {
    let vault = CredentialVault::new();
    let cases = [
        "bearer_token: None",
        "token: None",
        "api_key: None",
        "secret: None",
        "token: null",
        "token: nil",
        "token: Option<String>",
        "token: String",
        "token: bool",
        "token: std::string::String",
        "token: Some(",
        "let bearer_token: None",
        "token = \"None\"",
        "'token': 'null'",
        "{\"token\": null}",
        "token: Option<String>,",
    ];
    for case in cases {
        assert_eq!(vault.vault_in_text(case), case, "changed {case}");
    }
    assert_eq!(vault.stats().count, 0);
    assert_eq!(
        vault.vault_in_text("(None, None, None)"),
        "(None, None, None)"
    );
}

#[test]
fn real_credentials_still_enter_the_vault() {
    let github_token = ["ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7cF0iL3oR6"].concat();
    for case in [
        "Authorization: Bearer long-real-token-1234567890".to_owned(),
        github_token,
        "api_key = example-real-key-1234567890".to_owned(),
        "token: plausible-token-1234567890".to_owned(),
        "token: abc::def-secret-1234567890".to_owned(),
        "token: abc<def>-secret-1234567890".to_owned(),
    ] {
        let vault = CredentialVault::new();
        let vaulted = vault.vault_in_text(&case);
        assert!(vaulted.contains("{{CRED|"), "missed {case}");
        assert!(!vaulted.contains(&case), "retained {case}");
        assert_eq!(vault.resolve_all(&vaulted), case);
    }
}

#[test]
fn vaulted_text_always_passes_provider_attestation() {
    // A value learned from one match can reappear inside a later match
    // outside that match's secret capture: the user part of a URL whose
    // password equals the user, or a key-value label. Vaulting must cover
    // every span attestation checks, or the turn ends unrecoverably.
    for (first, later) in [
        (
            "DATABASE_URL=postgres://postgres:postgres@localhost:5432/app",
            "retry with postgres://postgres:postgres@127.0.0.1/app",
        ),
        (
            "password: deploybot",
            "token: deploybot-token-1234567890 for deploybot",
        ),
        (
            "postgres://admin:hunter22@db/app",
            "postgres://hunter22:hunter22@db/app",
        ),
    ] {
        let vault = CredentialVault::new();
        let vaulted_first = vault.vault_in_text(first);
        vault
            .attest_provider_text(&vaulted_first)
            .unwrap_or_else(|error| panic!("{first}: {error}"));
        let vaulted_later = vault.vault_in_text(later);
        vault
            .attest_provider_text(&vaulted_later)
            .unwrap_or_else(|error| panic!("{later} -> {vaulted_later}: {error}"));
        assert_eq!(vault.resolve_all(&vaulted_later), later);
    }
}

#[test]
fn provider_reference_attestation_requires_live_vault_ownership() {
    let vault = CredentialVault::new();
    let reference = vault.store("owned-value-1234567890", CredentialType::Token);
    let attestation = vault
        .attest_provider_text(&reference)
        .expect("owned reference");
    assert!(vault.has_attestation(attestation));
    assert!(
        CredentialVault::new()
            .attest_provider_text(&reference)
            .is_err()
    );
    assert!(
        vault
            .attest_provider_text("{{CRED:token:abcdef012345}}")
            .is_err()
    );
    assert!(vault.attest_provider_text("{{CRED:token:broken}}").is_err());
    vault.clear();
    assert!(!vault.has_attestation(attestation));
    assert!(vault.attest_provider_text(&reference).is_err());
}

#[test]
fn provider_attestation_expires_when_plaintext_becomes_a_known_credential() {
    let vault = CredentialVault::new();
    let plaintext = "late-registered-value-1234567890";
    let attestation = vault
        .attest_provider_text(plaintext)
        .expect("text is initially unvaulted");
    vault.store(plaintext, CredentialType::Secret);
    assert!(!vault.has_attestation(attestation));
    assert!(vault.attest_provider_text(plaintext).is_err());
}

#[test]
fn provider_attestation_rejects_plaintext_even_after_json_escaping() {
    let vault = CredentialVault::new();
    let raw = "line one\nquoted \"credential\"";
    let reference = vault.store(raw, CredentialType::Secret);
    assert!(vault.attest_provider_text(raw).is_err());
    assert!(
        vault
            .attest_provider_json(&json!({"nested": [{"value": raw}]}))
            .is_err()
    );
    let key_payload =
        serde_json::Value::Object(serde_json::Map::from_iter([(raw.to_owned(), json!(true))]));
    assert!(vault.attest_provider_json(&key_payload).is_err());
    assert!(
        vault
            .attest_provider_json(&json!({"nested": [{"value": reference}]}))
            .is_ok()
    );
}

#[test]
fn resolver_requires_exact_reference_spelling_and_kind() {
    let mut store = CredentialStore::new();
    let reference = store.store("vaulted-secret", CredentialType::Secret);
    let wrong_kind = reference.replace("|secret|", "|token|");
    let mixed_delimiters = reference.replacen("|secret|", ":secret|", 1);
    let legacy = reference.replace('|', ":");
    assert_eq!(store.resolve(&wrong_kind), None);
    assert_eq!(store.resolve(&mixed_delimiters), None);
    assert_eq!(store.resolve(&format!("prefix {reference}")), None);
    assert_eq!(store.resolve_all(&wrong_kind), wrong_kind);
    assert_eq!(store.resolve_all(&mixed_delimiters), mixed_delimiters);
    assert_eq!(store.resolve_all(&legacy), "vaulted-secret");
    assert_eq!(store.resolve_all(&reference), "vaulted-secret");
}

#[test]
fn resolver_does_not_recursively_expand_reference_text_in_a_secret() {
    let mut store = CredentialStore::new();
    let inner = store.store("inner-secret", CredentialType::Secret);
    let outer = store.store(&inner, CredentialType::Token);
    assert_eq!(
        store.resolve_all(&format!("{outer} {inner}")),
        format!("{inner} inner-secret")
    );
}

#[test]
fn publication_detection_covers_hexadecimal_credentials_without_digits() {
    let value = ["ebfacefa", "cedeafbe"].concat();
    assert!(publication_secret_kind(&format!("api_key = \"{value}\"")).is_some());
    assert!(publication_secret_kind(&format!("password = \"{}\"", value.to_uppercase())).is_some());
    assert!(publication_secret_kind(&format!("checksum = \"{value}\"")).is_none());
    assert!(publication_secret_kind("api_key = feedface").is_none());
}

#[test]
fn publication_detection_uses_formats_and_entropy_without_echoing_values() {
    let token = ["ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7cF0iL3oR6"].concat();
    assert!(publication_secret_kind(&token).is_some());
    assert!(publication_secret_kind("password = service_configuration").is_none());
    assert!(publication_secret_kind("token = $SERVICE_TOKEN").is_none());
    assert!(publication_secret_kind("password = op://vault/item/field").is_none());
    let assignment = format!("password = \"{}\"", "aB3dE6gH9jK2mN5pQ8sT");
    assert!(publication_secret_kind(&assignment).is_some());
}

#[test]
fn test_store_and_resolve() {
    let mut store = CredentialStore::new();
    let reference = store.store("sk-ant-test123", CredentialType::ApiKey);

    assert!(reference.starts_with("{{CRED|api_key|"));
    assert!(reference.ends_with("}}"));

    let resolved = store.resolve(&reference);
    assert_eq!(resolved, Some("sk-ant-test123".to_string()));
}

#[test]
fn test_deduplication() {
    let mut store = CredentialStore::new();
    let ref1 = store.store("secret", CredentialType::Secret);
    let ref2 = store.store("secret", CredentialType::Secret);

    assert_eq!(ref1, ref2);
    assert_eq!(store.len(), 1);
}

#[test]
fn cloned_vaults_share_credentials_but_separate_vaults_do_not() {
    let vault = CredentialVault::new();
    let clone = vault.clone();
    let isolated = CredentialVault::new();
    let secret = "credential-isolation-secret";
    let reference = vault.store(secret, CredentialType::Secret);

    assert_eq!(clone.resolve_all(&reference), secret);
    assert_eq!(isolated.resolve_all(&reference), reference);
}

#[test]
fn forked_vaults_survive_parent_clear_independently() {
    let parent = CredentialVault::new();
    let secret = "child-survives-parent-reset";
    let reference = parent.store(secret, CredentialType::Secret);
    let child = parent.fork();

    parent.clear();
    assert_eq!(child.resolve_all(&reference), secret);

    let child_reference = child.store("child-only-secret", CredentialType::Secret);
    assert_eq!(parent.resolve_all(&child_reference), child_reference);
}

#[test]
fn absorb_child_credentials_translates_only_new_references() {
    let parent = CredentialVault::new();
    let inherited_reference = parent.store("inherited-secret", CredentialType::Secret);
    let child = parent.fork();
    let child_reference = child.store("discovered-secret", CredentialType::Token);
    let generation = parent.generation();

    let mappings = parent.absorb_child_credentials_at_generation(&child, generation);

    assert!(!mappings.contains_key(&inherited_reference));
    let parent_reference = mappings
        .get(&child_reference)
        .expect("new child reference should transfer");
    assert_ne!(parent_reference, &child_reference);
    assert_eq!(parent.resolve_all(parent_reference), "discovered-secret");
    assert_eq!(
        CredentialVault::translate_references(&format!("value={child_reference}"), &mappings),
        format!("value={parent_reference}")
    );
}

#[test]
fn absorb_child_credentials_skips_stale_parent_generation() {
    let parent = CredentialVault::new();
    let child = parent.fork();
    let child_reference = child.store("stale-child-secret", CredentialType::Secret);
    let generation = parent.generation();

    parent.clear();
    let mappings = parent.absorb_child_credentials_at_generation(&child, generation);

    assert!(mappings.is_empty());
    assert_eq!(parent.stats().count, 0);
    assert_eq!(parent.resolve_all(&child_reference), child_reference);
}

#[test]
fn child_rekey_rejects_unowned_references() {
    let parent = CredentialVault::new();
    let child = parent.fork();
    let foreign = CredentialVault::new().store("foreign-secret", CredentialType::Token);
    assert!(parent.rekey_references_to(&child, &foreign).is_err());
    assert!(parent.rekey_references_to(&parent, &foreign).is_err());
}

#[test]
fn child_rekey_cannot_import_a_reference_after_parent_clear() {
    let parent = CredentialVault::new();
    let child = parent.fork();
    let reference = parent.store("late-parent-secret", CredentialType::Secret);
    let translated = parent
        .rekey_references_to(&child, &reference)
        .expect("live parent reference");
    assert_eq!(child.resolve_all(&translated), "late-parent-secret");

    let later = parent.store("revoked-parent-secret", CredentialType::Secret);
    parent.clear();
    assert!(parent.rekey_references_to(&child, &later).is_err());
    assert_eq!(child.resolve_all(&later), later);
}

#[test]
fn opposite_direction_rekeys_complete_without_lock_order_deadlock() {
    let left = CredentialVault::new();
    let right = CredentialVault::new();
    let left_reference = left.store("left-secret", CredentialType::Secret);
    let right_reference = right.store("right-secret", CredentialType::Secret);
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut handles = Vec::new();
    for (source, destination, reference) in [
        (left.clone(), right.clone(), left_reference),
        (right.clone(), left.clone(), right_reference),
    ] {
        let sender = sender.clone();
        handles.push(std::thread::spawn(move || {
            sender
                .send(source.rekey_references_to(&destination, &reference))
                .expect("send rekey result");
        }));
    }
    for _ in 0..2 {
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("rekeys must not deadlock")
                .is_ok()
        );
    }
    for handle in handles {
        handle.join().expect("rekey worker");
    }
}

#[test]
fn vault_replaces_arbitrary_values_already_registered_in_the_store() {
    let vault = CredentialVault::new();
    let reference = vault.store("arbitrary-password", CredentialType::Password);

    let vaulted = vault.vault_in_json(&json!({
        "prompt": "Use arbitrary-password in the child"
    }));
    assert_eq!(vaulted["prompt"], format!("Use {reference} in the child"));
    assert_eq!(
        vault.resolve_in_json(&vaulted),
        json!({"prompt": "Use arbitrary-password in the child"})
    );
}

#[test]
fn vault_does_not_rewrite_known_values_inside_existing_references() {
    let vault = CredentialVault::new();
    let reference = vault.store("password", CredentialType::Password);

    let vaulted = vault.vault_in_json(&json!({
        "prompt": format!("Use the existing reference {reference}")
    }));
    assert_eq!(
        vaulted["prompt"],
        format!("Use the existing reference {reference}")
    );
}

#[test]
fn vault_overlapping_values_does_not_rewrite_generated_references() {
    let vault = CredentialVault::new();
    let password_reference = vault.store("password", CredentialType::Password);
    vault.store("word", CredentialType::Secret);

    let vaulted = vault.vault_in_text("password");
    assert_eq!(vaulted, password_reference);
    assert_eq!(vault.resolve_all(&vaulted), "password");
}

#[test]
fn vault_scans_new_credentials_before_known_value_replacement() {
    let vault = CredentialVault::new();
    vault.store("word", CredentialType::Secret);
    let input = "password=new-secret";

    let vaulted = vault.vault_in_text(input);

    assert!(!vaulted.contains("new-secret"));
    assert!(vaulted.contains("{{CRED|password|"));
    assert_eq!(vault.resolve_all(&vaulted), input);
}

#[test]
fn clear_drops_references_and_does_not_expose_secret_in_debug_output() {
    let mut store = CredentialStore::new();
    let secret = "credential-that-must-not-appear-in-debug-output";
    let reference = store.store(secret, CredentialType::Secret);

    assert!(!format!("{store:?}").contains(secret));
    store.clear();

    assert!(store.is_empty());
    assert_eq!(store.resolve(&reference), None);
}

#[test]
fn test_resolve_all() {
    let mut store = CredentialStore::new();
    let ref1 = store.store("key1", CredentialType::ApiKey);
    let ref2 = store.store("key2", CredentialType::Token);

    let input = format!("Use {} and {} in command", ref1, ref2);
    let resolved = store.resolve_all(&input);

    assert_eq!(resolved, "Use key1 and key2 in command");
}

#[test]
fn test_resolve_in_json() {
    let mut store = CredentialStore::new();
    let reference = store.store("my-secret", CredentialType::Secret);

    let input = json!({
        "command": format!("echo {}", reference),
        "nested": {
            "key": reference.clone()
        },
        "array": [reference.clone(), "other"],
        "number": 42
    });

    let resolved = store.resolve_in_json(&input);

    assert_eq!(resolved["command"], "echo my-secret");
    assert_eq!(resolved["nested"]["key"], "my-secret");
    assert_eq!(resolved["array"][0], "my-secret");
    assert_eq!(resolved["array"][1], "other");
    assert_eq!(resolved["number"], 42);
}

#[test]
fn test_vault_credentials_in_json_roundtrip() {
    let vault = CredentialVault::new();
    let sample_key = ["sk", "-", "abc123def456ghi789jkl012mno345pqr678"].join("");
    let payload = json!({
        "header": format!("Authorization: Bearer {}", sample_key),
    });

    let vaulted = vault.vault_in_json(&payload);
    let header = vaulted.get("header").and_then(|v| v.as_str()).unwrap_or("");

    assert!(header.contains("{{CRED|"));
    assert!(!header.contains("abc123def456"));

    let resolved = vault.resolve_in_json(&vaulted);
    assert_eq!(resolved, payload);
}

#[test]
fn vault_roundtrip_resolves_sigv4_authorization_without_nested_references() {
    let vault = CredentialVault::new();
    let authorization = concat!(
        "Authorization: AWS4-HMAC-SHA256 ",
        "Credential=AKIAIOSFODNN7EXAMPLE/20260729/us-east-1/s3/aws4_request, ",
        "SignedHeaders=host;x-amz-date, ",
        "Signature=sigv4-signature-secret"
    );
    let payload = json!({ "header": authorization });

    let vaulted = vault.vault_in_json(&payload);
    let vaulted_header = vaulted["header"].as_str().unwrap_or("");
    assert!(
        vaulted_header.contains("{{CRED|"),
        "authorization should be vaulted"
    );

    let resolved = vault.resolve_in_json(&vaulted);
    let resolved_header = resolved["header"].as_str().unwrap_or("");
    assert_eq!(resolved, payload);
    assert!(
        !resolved_header.contains("{{CRED|"),
        "roundtrip left a nested credential reference: {resolved_header}"
    );
}

#[test]
fn vault_preserves_existing_reference_inside_structured_authorization() {
    let vault = CredentialVault::new();
    let reference = vault.store("nonce-secret", CredentialType::Token);
    let payload = json!({
        "header": format!("Authorization: Digest nonce=\"{reference}\""),
    });

    let vaulted = vault.vault_in_json(&payload);
    let vaulted_header = vaulted["header"].as_str().unwrap_or("");
    assert!(
        vaulted_header.contains(&reference),
        "vaulting replaced the existing credential reference"
    );
    assert!(!vaulted_header.contains("nonce=\""));

    let resolved = vault.resolve_in_json(&vaulted);
    let resolved_header = resolved["header"].as_str().unwrap_or("");
    assert_eq!(
        resolved_header,
        "Authorization: Digest nonce=\"nonce-secret\""
    );
    assert!(
        !resolved_header.contains(REFERENCE_PREFIX),
        "roundtrip left an unresolved nested reference: {resolved_header}"
    );
}

#[test]
fn vault_segments_mixed_structured_authorization_around_existing_reference() {
    let vault = CredentialVault::new();
    let reference = vault.store("nonce-secret", CredentialType::Token);
    let payload = json!({
        "header": format!(
            "Authorization: Digest nonce=\"{reference}\", response=\"response-secret\""
        ),
    });

    let vaulted = vault.vault_in_json(&payload);
    let vaulted_header = vaulted["header"].as_str().unwrap_or("");
    assert!(
        vaulted_header.contains(&reference),
        "vaulting replaced the existing credential reference"
    );
    assert!(
        !vaulted_header.contains("response-secret"),
        "mixed authorization left raw credential material"
    );

    let resolved = vault.resolve_in_json(&vaulted);
    let resolved_header = resolved["header"].as_str().unwrap_or("");
    assert_eq!(
        resolved_header,
        "Authorization: Digest nonce=\"nonce-secret\", response=\"response-secret\""
    );
    assert!(
        !resolved_header.contains(REFERENCE_PREFIX),
        "roundtrip left an unresolved nested reference: {resolved_header}"
    );
}

#[test]
fn portable_redaction_masks_nested_credentials_without_vault_references() {
    let api_key = ["sk-ant-", "abcdefghijklmnopqrstuvwxyz123456"].concat();
    let payload = json!({
        "message": format!("apiKey={api_key}"),
        "nested": [format!("Bearer {api_key}")],
    });

    let redacted = redact_credentials_in_json(&payload);
    let serialized = serde_json::to_string(&redacted).unwrap();

    assert!(!serialized.contains(&api_key));
    assert!(serialized.contains("[REDACTED:api_key:portable-export]"));
    assert!(!serialized.contains("{{CRED:"));
}

#[test]
fn portable_redaction_masks_uri_userinfo_and_generic_assignments() {
    let payload = json!({
        "database": "DATABASE_URL=postgres://alice:db-password@db.example/app",
        "password": "password = plain-secret",
        "credential": "credential: service-secret",
        "tokens": "token=plain-token access_token=access-secret refresh-token:refresh-secret authToken=auth-secret",
    });

    let redacted = redact_credentials_in_json(&payload);
    let serialized = serde_json::to_string(&redacted).unwrap();

    for secret in [
        "db-password",
        "plain-secret",
        "service-secret",
        "plain-token",
        "access-secret",
        "refresh-secret",
        "auth-secret",
    ] {
        assert!(!serialized.contains(secret));
    }
    assert!(serialized.contains("postgres://alice:[REDACTED:password:portable-export]@"));
}

#[test]
fn portable_redaction_masks_full_bearer_alphabet() {
    let payload = json!({
        "header": "Authorization: Bearer abc/remaining+secret~==",
    });

    let redacted = redact_credentials_in_json(&payload);
    let header = redacted["header"].as_str().unwrap_or("");
    assert!(!header.contains("remaining+secret"));
    assert!(header.contains("Bearer [REDACTED:token:portable-export]"));
}

#[test]
fn portable_redaction_masks_basic_authorization_credentials() {
    let payload = json!({
        "header": "Authorization: Basic dXNlcjpwYXNz",
        "negotiate": "Authorization: Negotiate TlRMTVNTUAAB",
        "digest": "Authorization: Digest username=\"alice\", nonce=\"nonce-secret\", response=\"response-secret\"",
        "sigv4": "Authorization: AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20260729/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-date, Signature=sigv4-signature-secret",
        "noncredential": "echo NotBasic dXNlcjpwYXNz",
        "ordinary_prose": "rg 'Basic authentication' packages",
        "authorization_prose": "documentation says Authorization matters",
    });

    let redacted = redact_credentials_in_json(&payload);
    let header = redacted["header"].as_str().unwrap_or("");
    assert!(!header.contains("dXNlcjpwYXNz"));
    assert!(header.contains("Basic [REDACTED:password:portable-export]"));
    let negotiate = redacted["negotiate"].as_str().unwrap_or("");
    assert!(!negotiate.contains("TlRMTVNTUAAB"));
    assert!(negotiate.contains("Negotiate [REDACTED:token:portable-export]"));
    let digest = redacted["digest"].as_str().unwrap_or("");
    assert!(!digest.contains("nonce-secret"));
    assert!(!digest.contains("response-secret"));
    assert!(digest.contains("Digest [REDACTED:token:portable-export]"));
    let sigv4 = redacted["sigv4"].as_str().unwrap_or("");
    assert!(!sigv4.contains("20260729/us-east-1/s3/aws4_request"));
    assert!(!sigv4.contains("sigv4-signature-secret"));
    assert!(sigv4.contains("AWS4-HMAC-SHA256 [REDACTED:token:portable-export]"));
    assert_eq!(
        redacted["noncredential"].as_str(),
        Some("echo NotBasic dXNlcjpwYXNz")
    );
    assert_eq!(
        redacted["ordinary_prose"].as_str(),
        Some("rg 'Basic authentication' packages")
    );
    assert_eq!(
        redacted["authorization_prose"].as_str(),
        Some("documentation says Authorization matters")
    );
}

#[test]
fn hosted_redaction_requires_authorization_context_for_bearer_prose() {
    let payload = json!({
        "header": "Authorization: Bearer abc/remaining+secret~==",
        "prose": "rg 'Bearer authentication' packages",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    assert_eq!(
        redacted["prose"].as_str(),
        Some("rg 'Bearer authentication' packages")
    );
    let header = redacted["header"].as_str().unwrap_or("");
    assert!(!header.contains("remaining+secret"));
    assert!(header.contains("Bearer [REDACTED:token:portable-export]"));
}

#[test]
fn hosted_redaction_masks_complete_quoted_credential_assignments() {
    for command in [
        "curl --data 'password=abc;remaining-secret' example.test",
        "curl --data 'user=x&password=abc;embedded-remaining-secret' example.test",
        "curl --data password=\"abc;remaining-secret\" example.test",
        "curl --data password=\"abc\\\"remaining-secret\" example.test",
        "curl --data password='abc'raw-password-secret example.test",
        "curl --data password=abc'remaining-secret' example.test",
        "curl --data password=a'b'c\"d\"e example.test",
        "curl --data password=abc,remaining-secret example.test",
    ] {
        let redacted = redact_tool_arguments_preserving_references(
            "bash",
            &json!({
                "command": command,
            }),
        );
        let command = redacted["command"].as_str().unwrap_or("");
        assert!(
            !command.contains("remaining-secret")
                && !command.contains("raw-password-secret")
                && !command.contains("a'b'c"),
            "credential segment leaked from {command}"
        );
        assert!(command.contains("[REDACTED:password:portable-export]"));
        assert!(command.contains("example.test"));
    }

    let array_assignment = redact_tool_arguments_preserving_references(
        "bash",
        &json!({
            "command": "password=(array-secret other-secret); password=$(printf dynamic-secret); password=`printf legacy-secret`; printf '%s' 'foo\\'; password=abc; echo next-command",
        }),
    );
    let command = array_assignment["command"].as_str().unwrap_or("");
    assert!(
        !command.contains("array-secret") && !command.contains("other-secret"),
        "array credential leaked from {command}"
    );
    assert!(!command.contains("dynamic-secret"));
    assert!(!command.contains("legacy-secret"));
    assert!(command.contains("[REDACTED:password:portable-export]"));
    assert!(command.contains("; echo next-command"));

    let shell_control = redact_tool_arguments_preserving_references(
        "bash",
        &json!({
            "command": "curl --data 'password=abc'raw-password-secret; echo next-command",
        }),
    );
    let command = shell_control["command"].as_str().unwrap_or("");
    assert!(!command.contains("raw-password-secret"));
    assert!(command.contains("; echo next-command"));
    assert_eq!(command.matches('\'').count(), 2);

    let opaque_payload = redact_credentials_in_json_preserving_references(&json!({
        "body": "password=abc;remaining-secret",
        "note": "password=abc; echo next-command",
    }));
    let opaque = opaque_payload["body"].as_str().unwrap_or("");
    assert!(!opaque.contains("remaining-secret"));
    assert_eq!(opaque, "password=[REDACTED:password:portable-export]");
    let note = opaque_payload["note"].as_str().unwrap_or("");
    assert!(!note.contains("next-command"));
    assert_eq!(note, "password=[REDACTED:password:portable-export]");
}

#[test]
fn hosted_redaction_preserves_ansi_c_quoted_text_and_later_shell_control() {
    let redacted = redact_tool_arguments_preserving_references(
        "bash",
        &json!({
            "command": r"printf '%s' $'foo\'bar'; password=abc; echo ok",
        }),
    );

    assert_eq!(
        redacted["command"].as_str(),
        Some(r"printf '%s' $'foo\'bar'; password=[REDACTED:password:portable-export]; echo ok")
    );
}

#[test]
fn hosted_redaction_does_not_treat_consumed_dollar_as_ansi_c_quote_prefix() {
    let redacted = redact_tool_arguments_preserving_references(
        "bash",
        &json!({
            "command": r"printf '<%s>' $$'foo\'bar' password=abc;trailing\'; echo ok",
        }),
    );

    let command = redacted["command"].as_str().unwrap_or("");
    assert!(
        !command.contains("trailing"),
        "the suffix inside the ordinary single-quoted credential token must be redacted"
    );
    assert!(command.contains("; echo ok"));
}

#[test]
fn hosted_redaction_does_not_infer_shell_syntax_from_a_custom_command_field() {
    let redacted = redact_tool_arguments_preserving_references(
        "custom.mcp",
        &json!({
            "command": "password=abc;remaining-secret",
        }),
    );
    assert_eq!(
        redacted["command"].as_str(),
        Some("password=[REDACTED:password:portable-export]")
    );

    let bash = redact_tool_arguments_preserving_references(
        "bash",
        &json!({
            "body": "password=abc;remaining-secret",
        }),
    );
    assert_eq!(
        bash["body"].as_str(),
        Some("password=[REDACTED:password:portable-export]")
    );
}

#[test]
fn portable_redaction_masks_ambiguous_credential_shaped_text() {
    let payload = json!({
        "password_source": "password: String",
        "token_source": "token: Option<String>",
    });

    let redacted = redact_credentials_in_json(&payload);
    let password_source = redacted["password_source"].as_str().unwrap_or("");
    let token_source = redacted["token_source"].as_str().unwrap_or("");
    assert!(!password_source.contains("password: String"));
    assert!(!token_source.contains("token: Option<String>"));
    assert!(password_source.contains("[REDACTED:password:portable-export]"));
    assert!(token_source.contains("[REDACTED:token:portable-export]"));
}

#[test]
fn portable_redaction_does_not_treat_uppercase_secrets_as_types() {
    let payload = json!({
        "password_source": "password: TOPSECRETVALUE",
        "token_source": "token: ABCDEFGHIJKLMNOPQRST",
    });

    let redacted = redact_credentials_in_json(&payload);
    let password_source = redacted["password_source"].as_str().unwrap_or("");
    let token_source = redacted["token_source"].as_str().unwrap_or("");
    assert!(!password_source.contains("TOPSECRETVALUE"));
    assert!(!token_source.contains("ABCDEFGHIJKLMNOPQRST"));
    assert!(password_source.contains("[REDACTED:password:portable-export]"));
    assert!(token_source.contains("[REDACTED:api_key:portable-export]"));
}

#[test]
fn portable_redaction_masks_process_local_vault_references() {
    let reference = "{{CRED:token:abcdef012345}}";
    let payload = json!({
        "standalone": reference,
        "command": format!("Authorization: Bearer {reference}"),
    });

    let redacted = redact_credentials_in_json(&payload);
    let serialized = serde_json::to_string(&redacted).unwrap();

    assert!(!serialized.contains("{{CRED:"));
    assert!(serialized.contains("[REDACTED:"));
}

#[test]
fn hosted_redaction_does_not_let_unclosed_reference_hide_later_bearer_secret() {
    let payload = json!({
        "command": "echo '{{CRED:'; curl -H 'Authorization: Bearer real-secret'",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains("real-secret"));
    assert!(command.contains("[REDACTED:token:portable-export]"));
}

#[test]
fn hosted_redaction_masks_closed_malformed_reference_containing_api_key() {
    let payload = json!({
        "command": "echo {{CRED:sk-ant-abcdefghijklmnopqrstuvwxyz123456}}",
        "delimited": "{{CRED:password:abc,remaining-secret}}",
        "whitespace": "{{CRED:password:abc remaining-secret}} after",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");
    let delimited = redacted["delimited"].as_str().unwrap_or("");
    let whitespace = redacted["whitespace"].as_str().unwrap_or("");

    assert!(!command.contains("sk-ant-abcdefghijklmnopqrstuvwxyz123456"));
    assert!(!command.contains("{{CRED:"));
    assert!(command.contains("[REDACTED:credential_reference:portable-export]"));
    assert!(!delimited.contains("remaining-secret"));
    assert!(!delimited.contains("{{CRED:"));
    assert_eq!(delimited, "[REDACTED:credential_reference:portable-export]");
    assert!(!whitespace.contains("remaining-secret"));
    assert!(!whitespace.contains("{{CRED:"));
    assert_eq!(
        whitespace,
        "[REDACTED:credential_reference:portable-export] after"
    );
}

#[test]
fn hosted_redaction_masks_closed_multiline_malformed_reference() {
    let payload = json!({
        "multiline": "{{CRED:password:abc\nremaining-secret}}",
        "multiline_with_spaces": "{{CRED:password:abc\nremaining secret\nmore-secret}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let multiline = redacted["multiline"].as_str().unwrap_or("");
    let multiline_with_spaces = redacted["multiline_with_spaces"].as_str().unwrap_or("");

    assert!(!multiline.contains("{{CRED:"));
    assert!(
        !multiline.contains("remaining-secret"),
        "malformed reference suffix leaked: {multiline}"
    );
    assert!(
        !multiline_with_spaces.contains("remaining secret")
            && !multiline_with_spaces.contains("more-secret"),
        "multiline malformed reference suffix leaked: {multiline_with_spaces}"
    );
    assert_eq!(multiline, "[REDACTED:credential_reference:portable-export]");
    assert_eq!(
        multiline_with_spaces,
        "[REDACTED:credential_reference:portable-export]"
    );
}

#[test]
fn hosted_redaction_does_not_merge_unclosed_marker_with_later_reference() {
    let valid_reference = "{{CRED:token:abcdef012345}}";
    let payload = json!({
        "command": format!(
            "echo '{{{{CRED:'\nkeep-this-output\n{valid_reference}"
        ),
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(command.contains("keep-this-output"));
    assert!(command.contains(valid_reference));
}

#[test]
fn hosted_redaction_does_not_claim_an_unrelated_template_closer() {
    let payload = json!({
        "command": "{{CRED:broken\nkeep-this-output\n{{ value }}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains("{{CRED:broken"));
    assert!(command.contains("keep-this-output"));
    assert!(command.contains("{{ value }}"));
    assert_eq!(
        command,
        "[REDACTED:credential_reference:portable-export]\nkeep-this-output\n{{ value }}"
    );
}

#[test]
fn hosted_redaction_masks_same_line_nested_braces_inside_malformed_reference() {
    let payload = json!({
        "command": "{{CRED:password:abc{{x}}remaining-secret}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains(REFERENCE_PREFIX));
    assert!(!command.contains("remaining-secret"));
    assert!(!command.contains("{{x}}"));
    assert_eq!(command, "[REDACTED:credential_reference:portable-export]");
}

#[test]
fn hosted_redaction_masks_cross_line_nested_braces_with_outer_close() {
    let payload = json!({
        "command": "{{CRED:password:abc\n{{x}}remaining-secret}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains(REFERENCE_PREFIX));
    assert!(!command.contains("remaining-secret"));
    assert!(!command.contains("{{x}}"));
    assert_eq!(command, "[REDACTED:credential_reference:portable-export]");
}

#[test]
fn hosted_redaction_masks_nested_braces_before_multiline_outer_close() {
    let payload = json!({
        "command": "{{CRED:password:abc\n{{x}}\nremaining-secret}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains(REFERENCE_PREFIX));
    assert!(!command.contains("remaining-secret"));
    assert!(!command.contains("{{x}}"));
    assert_eq!(command, "[REDACTED:credential_reference:portable-export]");
}

#[test]
fn hosted_redaction_accepts_outer_closer_on_its_own_line() {
    for command in [
        "{{CRED:password:abc\n{{x}}\nremaining-secret\n}}",
        "{{CRED:password:abc\r\n{{x}}\r\nremaining-secret\r\n\t}}",
    ] {
        let payload = json!({ "command": command });

        let redacted = redact_credentials_in_json_preserving_references(&payload);
        let command = redacted["command"].as_str().unwrap_or("");

        assert!(!command.contains(REFERENCE_PREFIX));
        assert!(!command.contains("remaining-secret"));
        assert!(!command.contains("{{x}}"));
        assert_eq!(command, "[REDACTED:credential_reference:portable-export]");
    }
}

#[test]
fn hosted_redaction_masks_nested_braces_across_lone_carriage_returns() {
    let payload = json!({
        "command": "{{CRED:password:abc\r{{x}}\rremaining-secret}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains(REFERENCE_PREFIX));
    assert!(!command.contains("remaining-secret"));
    assert!(!command.contains("{{x}}"));
    assert_eq!(command, "[REDACTED:credential_reference:portable-export]");
}

#[test]
fn hosted_redaction_bounds_lone_carriage_returns_before_unrelated_closer() {
    let payload = json!({
        "command": "{{CRED:broken\r{{x}}\rkeep-this-output\r{{ value }}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains("{{CRED:broken"));
    assert!(command.contains("{{x}}"));
    assert!(command.contains("keep-this-output"));
    assert!(command.contains("{{ value }}}"));
}

#[test]
fn hosted_redaction_does_not_reuse_overlapping_template_closer() {
    let payload = json!({
        "command": "{{CRED:broken\nkeep-this-output\n{{ value }}}",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");

    assert!(!command.contains("{{CRED:broken"));
    assert!(command.contains("keep-this-output"));
    assert!(command.contains("{{ value }}}"));
    assert_eq!(
        command,
        "[REDACTED:credential_reference:portable-export]\nkeep-this-output\n{{ value }}}"
    );
}

#[test]
fn credential_reference_scanner_is_linear_for_repeated_unclosed_prefixes() {
    let input = REFERENCE_PREFIX.repeat(2_000);

    let (ranges, scanned_bytes) = credential_reference_like_ranges_with_scan_count(&input);

    assert_eq!(ranges.len(), 2_000);
    assert!(
        scanned_bytes <= input.len() * 2,
        "scanner revisited bytes: scanned {scanned_bytes} for {} input bytes",
        input.len()
    );
}

#[test]
fn credential_reference_scanner_is_linear_for_unrelated_template_closers() {
    let entry_count = 2_000;
    let mut input = String::new();
    for _ in 0..entry_count {
        input.push_str("{{CRED:broken\nkeep-this-output\n{{ value }}\n");
    }

    let (ranges, scanned_bytes) = credential_reference_like_ranges_with_scan_count(&input);

    assert_eq!(ranges.len(), entry_count);
    assert!(
        scanned_bytes <= input.len() * 2,
        "scanner revisited bytes: scanned {scanned_bytes} for {} input bytes",
        input.len()
    );
}

#[test]
fn credential_reference_scanner_is_linear_for_same_line_nested_templates() {
    let entry_count = 2_000;
    let mut input = String::new();
    for _ in 0..entry_count {
        input.push_str("{{CRED:password:abc{{x}}remaining-secret}}\n");
    }

    let (ranges, scanned_bytes) = credential_reference_like_ranges_with_scan_count(&input);

    assert_eq!(ranges.len(), entry_count);
    assert!(
        scanned_bytes <= input.len() * 2,
        "scanner revisited bytes: scanned {scanned_bytes} for {} input bytes",
        input.len()
    );
}

#[test]
fn hosted_redaction_scans_reference_ranges_and_quote_state_linearly() {
    let entry_count = 2_000;
    let mut input = String::new();
    for index in 0..entry_count {
        let id = format!("{index:012x}");
        writeln!(
            &mut input,
            "password={{{{CRED:token:{id}}}}}raw-secret-{index}"
        )
        .unwrap();
    }
    let password_pattern = CREDENTIAL_PATTERNS
        .iter()
        .find(|pattern| {
            pattern.kind == CredentialType::Password
                && matches!(pattern.replace, ReplaceKind::KeyValue)
        })
        .expect("password assignment pattern");

    let (redacted, reference_checks, quote_scan_bytes, credential_scan_bytes) =
        redact_pattern_with_reference_checks(
            &input,
            password_pattern,
            true,
            StringRedactionContext::Shell,
        );

    assert_eq!(
        redacted.matches("{{CRED:token:").count(),
        entry_count,
        "canonical references must be preserved"
    );
    assert!(!redacted.contains("raw-secret-"));
    assert!(
        reference_checks <= entry_count * 3,
        "each ordered reference should be examined at most once plus overlap and adjacency look-ahead per secret; got {reference_checks}"
    );
    assert!(
        quote_scan_bytes <= input.len(),
        "shell quote state must advance monotonically; scanned {quote_scan_bytes} bytes for {} bytes of input",
        input.len()
    );
    assert!(
        credential_scan_bytes <= input.len(),
        "credential boundaries must cover disjoint ranges; scanned {credential_scan_bytes} bytes for {} bytes of input",
        input.len()
    );
}

#[test]
fn hosted_redaction_skips_credential_captures_already_covered_by_a_quoted_value() {
    let entry_count = 2_000;
    let body = (0..entry_count)
        .map(|index| format!("password=secret-{index}"))
        .collect::<Vec<_>>()
        .join("&");
    let input = format!("curl --data '{body}' example.test");
    let password_pattern = CREDENTIAL_PATTERNS
        .iter()
        .find(|pattern| {
            pattern.kind == CredentialType::Password
                && matches!(pattern.replace, ReplaceKind::KeyValue)
        })
        .expect("password assignment pattern");

    let (redacted, _, quote_scan_bytes, credential_scan_bytes) =
        redact_pattern_with_reference_checks(
            &input,
            password_pattern,
            true,
            StringRedactionContext::Shell,
        );

    assert!(!redacted.contains("secret-"));
    assert!(redacted.contains("example.test"));
    assert!(
        quote_scan_bytes <= input.len(),
        "shell quote state must advance monotonically; scanned {quote_scan_bytes} bytes for {} bytes of input",
        input.len()
    );
    assert!(
        credential_scan_bytes <= input.len(),
        "covered captures must not rescan the same quoted suffix; scanned {credential_scan_bytes} bytes for {} bytes of input",
        input.len()
    );
}

#[test]
fn hosted_redaction_preserves_vaulted_references_and_masks_surrounding_raw_text() {
    let reference = "{{CRED:token:abcdef012345}}";
    let payload = json!({
        "command": format!(
            "curl -H 'Authorization: Bearer {reference}' example.test password=raw-secret"
        ),
        "adjacent_bearer": format!("Authorization: Bearer {reference}raw-bearer-secret"),
        "adjacent_password": format!("password={reference}raw-password-secret"),
        "malformed_id": "password={{CRED:token:abc123}}raw-malformed-id-secret",
        "malformed_type":
            "password={{CRED:not_a_credential:abcdef012345}}raw-malformed-type-secret",
        "malformed_shape": "password={{CRED:token:abc:123}}raw-malformed-shape-secret",
        "aws_adjacent":
            "AWS_SECRET_KEY={{CRED:token:abcdef012345}}rawsecretlongenough",
        "aws_malformed_unicode":
            "AWS_SECRET_KEY={{CRED:token:éééééééééééééééé}}rawunicodesecret",
        "aws_multiple_references":
            "AWS_SECRET_KEY={{CRED:token:abcdef012345}}abcdefghijklmn{{CRED:password:fedcba543210}}rawmultisecret",
        "malformed_nested": "password={{CRED:token:{abc}}}rawnestedsecret",
        "malformed_unclosed": "password={{CRED:token:abcdefrawunclosedsecret",
    });

    let redacted = redact_credentials_in_json_preserving_references(&payload);
    let command = redacted["command"].as_str().unwrap_or("");
    assert!(command.contains(reference));
    assert!(!command.contains("raw-secret"));
    assert!(command.contains("[REDACTED:password:portable-export]"));
    let adjacent_bearer = redacted["adjacent_bearer"].as_str().unwrap_or("");
    assert!(adjacent_bearer.contains(reference));
    assert!(!adjacent_bearer.contains("raw-bearer-secret"));
    assert!(adjacent_bearer.contains("[REDACTED:token:portable-export]"));
    let adjacent_password = redacted["adjacent_password"].as_str().unwrap_or("");
    assert!(adjacent_password.contains(reference));
    assert!(!adjacent_password.contains("raw-password-secret"));
    assert!(adjacent_password.contains("[REDACTED:password:portable-export]"));
    let malformed_id = redacted["malformed_id"].as_str().unwrap_or("");
    assert!(!malformed_id.contains("{{CRED:"));
    assert!(!malformed_id.contains("raw-malformed-id-secret"));
    assert!(malformed_id.contains("[REDACTED:password:portable-export]"));
    let malformed_type = redacted["malformed_type"].as_str().unwrap_or("");
    assert!(!malformed_type.contains("{{CRED:"));
    assert!(!malformed_type.contains("raw-malformed-type-secret"));
    assert!(malformed_type.contains("[REDACTED:password:portable-export]"));
    let malformed_shape = redacted["malformed_shape"].as_str().unwrap_or("");
    assert!(!malformed_shape.contains("{{CRED:"));
    assert!(!malformed_shape.contains("raw-malformed-shape-secret"));
    assert!(malformed_shape.contains("[REDACTED:password:portable-export]"));
    let aws_adjacent = redacted["aws_adjacent"].as_str().unwrap_or("");
    assert!(aws_adjacent.contains(reference));
    assert!(!aws_adjacent.contains("rawsecretlongenough"));
    assert!(aws_adjacent.contains("[REDACTED:secret:portable-export]"));
    let aws_malformed_unicode = redacted["aws_malformed_unicode"].as_str().unwrap_or("");
    assert!(!aws_malformed_unicode.contains("{{CRED:"));
    assert!(!aws_malformed_unicode.contains("rawunicodesecret"));
    assert!(aws_malformed_unicode.contains("[REDACTED:secret:portable-export]"));
    let aws_multiple_references = redacted["aws_multiple_references"].as_str().unwrap_or("");
    assert!(aws_multiple_references.contains("{{CRED:token:abcdef012345}}"));
    assert!(aws_multiple_references.contains("{{CRED:password:fedcba543210}}"));
    assert!(!aws_multiple_references.contains("abcdefghijklmn"));
    assert!(!aws_multiple_references.contains("rawmultisecret"));
    assert!(aws_multiple_references.contains("[REDACTED:secret:portable-export]"));
    let malformed_nested = redacted["malformed_nested"].as_str().unwrap_or("");
    assert!(!malformed_nested.contains("{{CRED:"));
    assert!(!malformed_nested.contains("rawnestedsecret"));
    assert!(malformed_nested.contains("[REDACTED:password:portable-export]"));
    let malformed_unclosed = redacted["malformed_unclosed"].as_str().unwrap_or("");
    assert!(!malformed_unclosed.contains("{{CRED:"));
    assert!(!malformed_unclosed.contains("rawunclosedsecret"));
    assert!(malformed_unclosed.contains("[REDACTED:password:portable-export]"));
}

#[test]
fn vault_roundtrips_uri_userinfo_and_generic_assignments() {
    let vault = CredentialVault::new();
    let payload = json!({
        "command": "connect postgres://alice:db-password@db.example/app password=plain-secret",
    });

    let vaulted = vault.vault_in_json(&payload);
    let serialized = serde_json::to_string(&vaulted).unwrap();
    assert!(!serialized.contains("db-password"));
    assert!(!serialized.contains("plain-secret"));
    assert_eq!(vault.resolve_in_json(&vaulted), payload);
}

#[test]
fn test_vaults_private_key_blocks() {
    let vault = CredentialVault::new();
    let rsa_label = ["RSA", "PRIVATE", "KEY"].join(" ");
    let private_key = [
        "-----BEGIN ",
        rsa_label.as_str(),
        "-----\n",
        "MIIEpAIBAAKCAQEA...",
        "\n-----END RSA PRIVATE KEY-----",
    ]
    .join("");
    let payload = json!({
        "key": private_key,
    });

    let vaulted = vault.vault_in_json(&payload);
    let value = vaulted.get("key").and_then(|v| v.as_str()).unwrap_or("");

    assert!(value.contains("{{CRED|"));
    assert!(!value.contains("MIIEpAIB"));
    assert!(!value.contains("END RSA PRIVATE KEY"));
}

#[test]
fn test_vaults_jwt_and_aws_secret() {
    let vault = CredentialVault::new();
    let aws_secret = ["wJalrXUtnFEMI/K7MDENG", "/bPxRfiCY", "EXAMPLEKEY"].join("");
    let jwt = [
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0",
        "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    ]
    .join(".");
    let payload = json!({
        "header": format!("AWS_SECRET_ACCESS_KEY={aws_secret}"),
        "token": jwt,
    });

    let vaulted = vault.vault_in_json(&payload);
    let header = vaulted.get("header").and_then(|v| v.as_str()).unwrap_or("");
    let token = vaulted.get("token").and_then(|v| v.as_str()).unwrap_or("");

    assert!(header.contains("{{CRED|"));
    assert!(!header.contains("EXAMPLEKEY"));
    assert!(token.contains("{{CRED|"));
    assert!(!token.contains("SflKxwRJSMeKKF2Q"));
}

#[test]
fn test_has_references() {
    assert!(CredentialStore::has_references(
        "test {{CRED:api_key:abcdef012345}} end"
    ));
    assert!(!CredentialStore::has_references("no references here"));
    assert!(!CredentialStore::has_references(
        "test {{CRED:api_key:abc123}} end"
    ));
}

#[test]
fn test_unknown_reference() {
    let mut store = CredentialStore::new();
    let result = store.resolve("{{CRED:api_key:nonexistent}}");
    assert_eq!(result, None);
}

#[test]
fn test_clear() {
    let mut store = CredentialStore::new();
    store.store("secret1", CredentialType::Secret);
    store.store("secret2", CredentialType::Secret);

    assert_eq!(store.len(), 2);

    store.clear();

    assert!(store.is_empty());
}

#[test]
fn test_stats() {
    let mut store = CredentialStore::new();
    let ref1 = store.store("key1", CredentialType::ApiKey);
    store.store("key2", CredentialType::ApiKey);
    store.store("token1", CredentialType::Token);

    // Resolve a few times
    store.resolve(&ref1);
    store.resolve(&ref1);

    let stats = store.stats();
    assert_eq!(stats.count, 3);
    assert_eq!(stats.types.get(&CredentialType::ApiKey), Some(&2));
    assert_eq!(stats.types.get(&CredentialType::Token), Some(&1));
    assert_eq!(stats.total_resolves, 2);
}

#[test]
fn test_credential_type_roundtrip() {
    let types = [
        CredentialType::ApiKey,
        CredentialType::Token,
        CredentialType::Password,
        CredentialType::Secret,
        CredentialType::PrivateKey,
        CredentialType::ConnectionString,
        CredentialType::Unknown,
    ];

    for cred_type in types {
        let s = cred_type.as_str();
        let parsed = CredentialType::from_str(s);
        assert_eq!(parsed, cred_type);
    }
}
