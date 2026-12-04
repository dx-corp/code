pub(super) fn from_args(args: &serde_json::Value) -> Vec<String> {
    if args.get("confirmation").is_some() || args.get("form").is_some() {
        return Vec::new();
    }
    let Some(choices) = args.get("choices").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    if !(2..=4).contains(&choices.len()) {
        return Vec::new();
    }
    let mut labels = Vec::with_capacity(choices.len());
    for choice in choices {
        let Some(label) = choice.as_str().map(str::trim) else {
            return Vec::new();
        };
        if label.is_empty()
            || label.chars().count() > 120
            || label.chars().any(char::is_control)
            || labels.contains(&label)
        {
            return Vec::new();
        }
        labels.push(label);
    }
    labels.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::from_args;
    use serde_json::json;

    #[test]
    fn short_unique_choices_preserve_their_order() {
        let args = json!({"choices": [" Customer dashboard ", "Public API"]});
        assert_eq!(from_args(&args), ["Customer dashboard", "Public API"]);
    }

    #[test]
    fn invalid_choices_and_special_questions_still_accept_text() {
        for args in [
            json!({"choices": ["One", " One "]}),
            json!({"choices": ["One", " "]}),
            json!({"choices": ["One", "a".repeat(121)]}),
            json!({"choices": ["One", "Two\nchoices"]}),
            json!({"choices": ["One", "Two"], "confirmation": {}}),
            json!({"choices": ["One", "Two"], "form": {}}),
        ] {
            assert!(from_args(&args).is_empty());
        }
    }
}
