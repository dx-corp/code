//! Vault data fields without rewriting protocol tags or continuation bytes.

use super::*;

pub(super) fn vault_history(messages: &[Message], vault: &CredentialVault) -> Result<Vec<Message>> {
    vault_history_impl(messages, vault, false, None)
}

/// Local session checkpoint, never a provider payload. Retain projection identity
/// so resume does not duplicate already admitted images.
pub(super) fn vault_checkpoint(
    messages: &[Message],
    vault: &CredentialVault,
) -> Result<Vec<Message>> {
    vault_history_impl(messages, vault, true, None)
}

pub(super) fn vault_shared(
    messages: &[Message],
    vault: &CredentialVault,
    misses: Option<&mut PatternMisses>,
) -> Result<Arc<Vec<Message>>> {
    #[cfg(feature = "test-support")]
    PROVIDER_HISTORY_VAULT_PASSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Arc::new(vault_history_impl(
        messages, vault, false, misses,
    )?))
}

fn vault_history_impl(
    messages: &[Message],
    vault: &CredentialVault,
    preserve_image_owner: bool,
    mut misses: Option<&mut PatternMisses>,
) -> Result<Vec<Message>> {
    let mut vault_text = |text: &str| vault.vault_provider_text(text, misses.as_deref_mut());
    let mut safe = messages.to_vec();
    for message in &mut safe {
        match &mut message.content {
            MessageContent::Text(text) => *text = vault_text(text),
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text } => *text = vault_text(text),
                        ContentBlock::AttributedText { text, provenance } => {
                            super::provenance::vault_attributed_text(text, provenance, vault);
                        }
                        ContentBlock::Thinking { thinking, .. } => {
                            *thinking = vault_text(thinking);
                        }
                        ContentBlock::ToolUse { input, .. } => *input = vault.vault_in_json(input),
                        ContentBlock::ToolResult { content, .. } => {
                            *content = vault_text(content);
                        }
                        ContentBlock::Image {
                            source: ImageSource::Url { url },
                        } => {
                            *url = vault_text(url);
                        }
                        ContentBlock::Image {
                            source: ImageSource::Base64 { owner, .. },
                        } => {
                            if !preserve_image_owner {
                                *owner = None;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(safe)
}

pub(super) fn attest_history(
    messages: &[Message],
    vault: &CredentialVault,
) -> Result<CredentialAttestation> {
    let attestation = vault.attest_provider_text("").map_err(anyhow::Error::msg)?;
    let text = |value: &str| check(attestation, vault.attest_provider_text(value));
    let identifier = |value: &str| check(attestation, vault.attest_provider_identifier(value));
    for message in messages {
        match &message.content {
            MessageContent::Text(value) => text(value)?,
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text: value } => text(value)?,
                        ContentBlock::AttributedText {
                            text: value,
                            provenance,
                        } => {
                            text(value)?;
                            if let Some(origin) = &provenance.origin {
                                text(origin)?;
                            }
                            for derived in &provenance.derived_from {
                                if let Some(origin) = &derived.origin {
                                    text(origin)?;
                                }
                            }
                        }
                        ContentBlock::Thinking {
                            thinking,
                            signature,
                        } => {
                            text(thinking)?;
                            if let Some(signature) = signature {
                                identifier(signature)?;
                            }
                        }
                        ContentBlock::ToolUse {
                            id,
                            name,
                            input,
                            gemini_context,
                        } => {
                            identifier(id)?;
                            identifier(name)?;
                            check(attestation, vault.attest_provider_json(input))?;
                            if let Some(context) = gemini_context {
                                identifier(&context.native_name)?;
                                if let Some(id) = &context.native_id {
                                    identifier(id)?;
                                }
                                if let Some(signature) = &context.thought_signature {
                                    identifier(signature)?;
                                }
                            }
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            identifier(tool_use_id)?;
                            text(content)?;
                        }
                        ContentBlock::Image { source } => match source {
                            ImageSource::Base64 {
                                media_type, data, ..
                            } => {
                                identifier(media_type)?;
                                identifier(data)?;
                            }
                            ImageSource::Url { url } => text(url)?,
                        },
                    }
                }
            }
        }
    }
    Ok(attestation)
}

fn check(
    expected: CredentialAttestation,
    actual: std::result::Result<CredentialAttestation, &'static str>,
) -> Result<()> {
    anyhow::ensure!(
        expected == actual.map_err(anyhow::Error::msg)?,
        "credential vault changed during provider request preparation"
    );
    Ok(())
}

fn schema_protocol_keyword(key: &str) -> bool {
    matches!(
        key,
        "type"
            | "required"
            | "enum"
            | "const"
            | "format"
            | "pattern"
            | "$ref"
            | "$schema"
            | "$id"
            | "$anchor"
    )
}

fn attest_protocol_json(value: &Value, vault: &CredentialVault) -> Result<()> {
    match value {
        Value::String(text) => {
            vault
                .attest_provider_identifier(text)
                .map_err(anyhow::Error::msg)?;
        }
        Value::Array(values) => {
            for value in values {
                attest_protocol_json(value, vault)?;
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                vault
                    .attest_provider_identifier(key)
                    .map_err(anyhow::Error::msg)?;
                attest_protocol_json(value, vault)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn attest_schema(value: &Value, vault: &CredentialVault) -> Result<()> {
    match value {
        Value::String(text) => {
            vault
                .attest_provider_text(text)
                .map_err(anyhow::Error::msg)?;
        }
        Value::Array(values) => {
            for value in values {
                attest_schema(value, vault)?;
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                vault
                    .attest_provider_identifier(key)
                    .map_err(anyhow::Error::msg)?;
                if schema_protocol_keyword(key) {
                    attest_protocol_json(value, vault)?;
                } else {
                    attest_schema(value, vault)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn vault_tools(
    tools: &[Tool],
    vault: &CredentialVault,
    mut misses: Option<&mut PatternMisses>,
) -> Result<Arc<Vec<Tool>>> {
    let mut safe_tools = Vec::with_capacity(tools.len());
    for tool in tools {
        vault
            .attest_provider_identifier(&tool.name)
            .map_err(anyhow::Error::msg)?;
        let mut safe = tool.clone();
        safe.namespace_instructions = None;
        safe.description = vault.vault_provider_text(&tool.description, misses.as_deref_mut());
        safe.input_schema =
            vault_provider_schema(&tool.input_schema, vault, misses.as_deref_mut())?;
        safe_tools.push(safe);
    }
    // A later description can introduce a known value that appeared earlier
    // only as a schema key or tool name. Validate structural names again with
    // the complete vault before handing the definitions to the provider.
    for safe in &mut safe_tools {
        vault
            .attest_provider_identifier(&safe.name)
            .map_err(anyhow::Error::msg)?;
        safe.description = vault.vault_provider_text(&safe.description, misses.as_deref_mut());
        safe.input_schema =
            vault_provider_schema(&safe.input_schema, vault, misses.as_deref_mut())?;
    }
    Ok(Arc::new(safe_tools))
}

fn vault_provider_schema(
    value: &Value,
    vault: &CredentialVault,
    mut misses: Option<&mut PatternMisses>,
) -> Result<Value> {
    match value {
        Value::String(text) => Ok(Value::String(vault.vault_provider_text(text, misses))),
        Value::Array(values) => Ok(Value::Array(
            values
                .iter()
                .map(|value| vault_provider_schema(value, vault, misses.as_deref_mut()))
                .collect::<Result<Vec<_>>>()?,
        )),
        Value::Object(entries) => {
            let mut safe = serde_json::Map::new();
            for (key, value) in entries {
                vault
                    .attest_provider_identifier(key)
                    .map_err(anyhow::Error::msg)?;
                safe.insert(
                    key.clone(),
                    if schema_protocol_keyword(key) {
                        attest_protocol_json(value, vault)?;
                        value.clone()
                    } else {
                        vault_provider_schema(value, vault, misses.as_deref_mut())?
                    },
                );
            }
            Ok(Value::Object(safe))
        }
        _ => Ok(value.clone()),
    }
}

pub(super) fn attest_tools(
    tools: &[Tool],
    vault: &CredentialVault,
) -> Result<CredentialAttestation> {
    let attestation = vault.attest_provider_text("").map_err(anyhow::Error::msg)?;
    for tool in tools {
        check(attestation, vault.attest_provider_identifier(&tool.name))?;
        check(attestation, vault.attest_provider_text(&tool.description))?;
        attest_schema(&tool.input_schema, vault)?;
    }
    anyhow::ensure!(
        vault.has_attestation(attestation),
        "credential vault changed during provider request preparation"
    );
    Ok(attestation)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reused_tool_text_tracks_later_credentials_and_checks_protocol_fields() {
        let vault = CredentialVault::new();
        let mut misses = PatternMisses::default();
        let value = "fixture-0123456789";
        let tool = Tool::new("example", format!("Use {value}")).with_schema(serde_json::json!({
            "type": "object",
            "properties": {"x": {"description": value, "examples": [value]}}
        }));
        let tools = [tool];
        let first = vault_tools(&tools, &vault, Some(&mut misses)).unwrap();
        assert!(first[0].description.contains(value));

        let reference = vault.store(value, crate::agent::CredentialType::Password);
        let safe = vault_tools(&tools, &vault, Some(&mut misses)).unwrap();
        assert_eq!(safe[0].description, format!("Use {reference}"));
        let property = &safe[0].input_schema["properties"]["x"];
        assert_eq!(property["description"], reference);
        assert_eq!(property["examples"][0], reference);
        attest_tools(&safe, &vault).unwrap();
        let invalid = Tool::new("example", "").with_schema(serde_json::json!({"enum":[value]}));
        assert!(vault_tools(&[invalid], &vault, Some(&mut misses)).is_err());
    }

    #[test]
    fn local_checkpoint_retains_image_identity_but_provider_projection_strips_it() {
        let vault = CredentialVault::new();
        let owner = crate::ai::ToolImageOwner {
            call_id: "image-call".into(),
            index: 0,
        };
        let messages = vec![Message {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "aGVsbG8=".into(),
                    owner: Some(owner.clone()),
                },
            }]),
        }];
        let local = vault_checkpoint(&messages, &vault).unwrap();
        let provider = vault_history(&messages, &vault).unwrap();
        assert_eq!(
            serde_json::to_value(local).unwrap()[0]["content"][0]["source"]["owner"],
            serde_json::to_value(owner).unwrap()
        );
        assert!(
            serde_json::to_value(provider).unwrap()[0]["content"][0]["source"]
                .get("owner")
                .is_none()
        );
    }

    #[test]
    fn provenance_text_and_origins_are_vaulted_without_relabeling_sources() {
        let vault = CredentialVault::new();
        let reference = vault.store("source-secret", crate::agent::CredentialType::Password);
        let messages = vec![Message {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::AttributedText {
                text: "content source-secret".into(),
                provenance: maestro_ai::ContentProvenance {
                    source: maestro_ai::ContentSource::Repository,
                    origin: Some("source-secret/AGENTS.md".into()),
                    derived_from: vec![maestro_ai::ContentOrigin {
                        source: maestro_ai::ContentSource::Hook,
                        origin: Some("source-secret/hook".into()),
                    }],
                },
            }]),
        }];
        assert!(attest_history(&messages, &vault).is_err());
        let safe = vault_history(&messages, &vault).unwrap();
        attest_history(&safe, &vault).unwrap();
        let serialized = serde_json::to_string(&safe).unwrap();
        assert!(!serialized.contains("source-secret"));
        assert!(serialized.contains(&reference));
        let MessageContent::Blocks(parts) = &safe[0].content else {
            panic!("parts")
        };
        let ContentBlock::AttributedText { provenance, .. } = &parts[0] else {
            panic!("attribution")
        };
        assert_eq!(provenance.source, maestro_ai::ContentSource::Repository);
        assert_eq!(
            provenance.derived_from[0].source,
            maestro_ai::ContentSource::Hook
        );
    }

    #[test]
    fn a_short_password_cannot_rewrite_roles_tags_schema_or_continuation_bytes() {
        let vault = CredentialVault::new();
        let reference = vault.store("a", crate::agent::CredentialType::Password);
        let history = Arc::new(vec![
            Message {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![
                    ContentBlock::Thinking {
                        thinking: "a".into(),
                        signature: Some("dataaaaSignature".into()),
                    },
                    ContentBlock::ToolUse {
                        id: "call_1".into(),
                        name: "bash".into(),
                        input: serde_json::json!({"path":"a"}),
                        gemini_context: Some(crate::ai::GeminiToolContext {
                            native_name: "bash".into(),
                            native_id: Some("call_1".into()),
                            thought_signature: Some("dataaaaSignature".into()),
                        }),
                    },
                    ContentBlock::Image {
                        source: ImageSource::Base64 {
                            media_type: "image/png".into(),
                            data: "aaaa".into(),
                            owner: None,
                        },
                    },
                ]),
            },
            Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: "a".into(),
                    is_error: Some(false),
                }]),
            },
            Message {
                role: Role::System,
                content: MessageContent::Text("a".into()),
            },
        ]);
        let original = serde_json::to_value(history.as_ref()).unwrap();
        let config = RequestConfig {
            system: Some("a".into()),
            tools: Arc::new(vec![Tool {
                namespace_instructions: None,
                name: "bash".into(),
                description: "a".into(),
                input_schema: serde_json::json!({"type":"object", "additionalProperties":false,
                    "required":["path"], "properties":{"path":{"type":"array", "items":{"type":"string"}}}}),
                output_schema: None,
                schema_enforcement: crate::ai::ToolSchemaEnforcement::Require,
            }]),
            ..RequestConfig::default()
        };
        let expected_schema = config.tools[0].input_schema.clone();
        let safe = ProviderSafeRequest::prepare(&history, config, &vault).unwrap();
        safe.ensure_current(&vault).unwrap();
        let wire = serde_json::to_value(safe.messages.as_ref()).unwrap();
        assert_eq!(wire[0]["role"], "assistant");
        assert_eq!(wire[1]["role"], "user");
        assert_eq!(wire[2]["role"], "system");
        assert_eq!(wire[0]["content"][0]["type"], "thinking");
        assert_eq!(wire[0]["content"][0]["thinking"], reference);
        assert_eq!(wire[0]["content"][0]["signature"], "dataaaaSignature");
        assert_eq!(wire[0]["content"][1]["name"], "bash");
        assert_eq!(wire[0]["content"][1]["id"], "call_1");
        assert_eq!(wire[0]["content"][1]["input"]["path"], reference);
        assert_eq!(
            wire[0]["content"][1]["gemini_context"],
            original[0]["content"][1]["gemini_context"]
        );
        assert_eq!(wire[0]["content"][2], original[0]["content"][2]);
        assert_eq!(wire[1]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(wire[1]["content"][0]["content"], reference);
        assert_eq!(wire[2]["content"], reference);
        assert_eq!(safe.config.system.as_deref(), Some(reference.as_str()));
        assert_eq!(safe.config.tools[0].description, reference);
        assert_eq!(safe.config.tools[0].input_schema, expected_schema);
        assert_eq!(
            safe.config.tools[0].schema_enforcement,
            crate::ai::ToolSchemaEnforcement::Require
        );
        assert_eq!(serde_json::to_value(history.as_ref()).unwrap(), original);
        let _: Vec<Message> =
            serde_json::from_value(wire).expect("typed history still round trips");
    }

    #[test]
    fn protocol_identifiers_still_reject_actual_credentials_and_forged_references() {
        let vault = CredentialVault::new();
        vault.store("a", crate::agent::CredentialType::Password);
        for identifier in ["a", "prefix_a_suffix", "{{CRED|password|0123456789ab}}"] {
            assert!(
                vault.attest_provider_identifier(identifier).is_err(),
                "{identifier}"
            );
        }
        assert!(
            vault.attest_provider_text("bash").is_err(),
            "free content stays strict"
        );
        assert!(
            vault
                .attest_provider_json(&serde_json::json!({"a":"safe"}))
                .is_err()
        );
        let longer = "vaulted-token-1234567890";
        vault.store(longer, crate::agent::CredentialType::Token);
        assert!(
            vault
                .attest_provider_identifier(&format!("prefix{longer}suffix"))
                .is_err()
        );
        assert!(
            vault
                .attest_provider_json(&serde_json::json!({"nested":{"value":longer}}))
                .is_err()
        );
    }
}
