//! Unit tests of the engine module's private helpers.

use super::*;

mod search_spec_tests {
    use super::*;

    #[test]
    fn the_always_on_search_description_is_task_scoped_and_small() {
        let spec = search_spec();
        assert!(
            spec.description
                .contains("operation needed for the person's task"),
            "{}",
            spec.description
        );
        assert!(
            spec.description
                .contains("Reuse a tool whose description and schema are already available"),
            "{}",
            spec.description
        );
        assert!(
            !spec.description.contains("CC6"),
            "no catalog content in the always-on text"
        );
        // Sent on every step: keep the whole description small.
        assert!(spec.description.len() / 4 <= 70, "{}", spec.description);
    }
}

mod argument_schema_cache_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn argument_schema_compiles_once_per_document() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "q": { "type": "string" } },
            "required": ["q"]
        });
        let first = compiled_validator(&schema).expect("schema");
        let second = compiled_validator(&schema).expect("same schema");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(
            first
                .iter_errors(&serde_json::json!({"q": "one"}))
                .next()
                .is_none()
        );
        assert!(
            first
                .iter_errors(&serde_json::json!({"q": "two"}))
                .next()
                .is_none()
        );
        assert!(first.iter_errors(&serde_json::json!({})).next().is_some());
        let other = compiled_validator(&serde_json::json!({"type": "object"})).expect("object");
        assert!(!Arc::ptr_eq(&first, &other));

        let invalid = serde_json::json!({"type": 1});
        let key: [u8; 32] = Sha256::digest(serde_json::to_vec(&invalid).unwrap()).into();
        assert!(compiled_validator(&invalid).is_err());
        assert!(
            !argument_schema_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&key)
        );
    }
}
