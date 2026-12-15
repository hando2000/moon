#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    struct Source {
        color: Colors,
    }

    #[derive(Deserialize)]
    struct Colors {
        tokens: Vec<Token>,
    }

    #[derive(Deserialize)]
    struct Token {
        name: String,
        value: serde_json_lenient::Value,
    }

    #[test]
    fn canonical_color_tokens_are_preserved() -> anyhow::Result<()> {
        let source: Source = serde_json_lenient::from_str(include_str!(
            "../../../../assets/design-tokens/tokens.json"
        ))?;
        let tokens: HashMap<_, _> = source
            .color
            .tokens
            .iter()
            .map(|token| (&*token.name, &token.value))
            .collect();
        for (name, theme, expected) in [
            ("border-subtle", "nocturne", "#262b3d"),
            ("syntax-predictive", "nocturne", "#c4914a"),
            ("syntax-predictive", "daymoon", "#865a1b"),
            ("syntax-predictive", "eclipse", "#ffe2a8"),
            ("ghost-selected-inactive", "nocturne", "#9fb4ff14"),
            ("ghost-selected-inactive", "daymoon", "#5468cf12"),
            ("ghost-selected-inactive", "eclipse", "#c9d6ff29"),
        ] {
            let actual = tokens
                .get(name)
                .and_then(|value| value.get(theme))
                .and_then(|value| value.as_str());
            assert_eq!(actual, Some(expected), "{name} ({theme})");
        }
        Ok(())
    }
}
