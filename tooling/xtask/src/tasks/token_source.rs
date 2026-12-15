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
    fn easing_curves_are_structured() -> anyhow::Result<()> {
        let source: serde_json_lenient::Value = serde_json_lenient::from_str(include_str!(
            "../../../../assets/design-tokens/tokens.json"
        ))?;
        let tokens = source["easing"]["tokens"]
            .as_array()
            .expect("easing tokens");
        for (name, expected) in [
            ("easing-moon-ease", [0.22, 1.0, 0.36, 1.0]),
            ("easing-tide", [0.65, 0.0, 0.35, 1.0]),
            ("easing-moonset", [0.55, 0.0, 0.75, 0.25]),
            ("easing-eclipse", [0.7, 0.0, 0.84, 0.0]),
        ] {
            let token = tokens
                .iter()
                .find(|token| token["name"] == name)
                .expect("curve");
            let values = token["value"].as_array().expect("curve values");
            assert_eq!(values.len(), expected.len());
            for (value, expected) in values.iter().zip(expected) {
                assert_eq!(value.as_f64(), Some(expected), "{name}");
            }
        }
        Ok(())
    }

    #[test]
    fn extensions_identify_sources_for_required_tokens() -> anyhow::Result<()> {
        let contents = include_str!("../../../../assets/design-tokens/moon-extensions.json");
        let source: serde_json_lenient::Value = serde_json_lenient::from_str(contents)?;
        let tokens = source["tokens"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing extension tokens"))?;
        for name in [
            "scrim-default",
            "scrim-eclipse",
            "border-width",
            "focus-glow-blur",
            "rim-alpha",
            "easing-drift",
            "accent-human-pressed",
            "accent-agent-pressed",
            "nocturne-translucent",
        ] {
            let token = tokens
                .iter()
                .find(|token| token["name"] == name)
                .ok_or_else(|| anyhow::anyhow!("missing {name}"))?;
            assert!(
                token["source"]
                    .as_str()
                    .is_some_and(|source| !source.is_empty()),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn extensions_preserve_approved_values() -> anyhow::Result<()> {
        let source: serde_json_lenient::Value = serde_json_lenient::from_str(include_str!(
            "../../../../assets/design-tokens/moon-extensions.json"
        ))?;
        let tokens = source["tokens"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing tokens"))?;
        for (name, theme, expected) in [
            ("scrim-default", "nocturne", "#07080d7a"),
            ("scrim-default", "daymoon", "#0b0d1430"),
            ("accent-human-pressed", "eclipse", "#9fb4ff"),
            ("accent-agent-pressed", "daymoon", "#865a1b"),
        ] {
            let token = tokens
                .iter()
                .find(|token| token["name"] == name)
                .ok_or_else(|| anyhow::anyhow!("missing {name}"))?;
            assert_eq!(
                token["value"][theme].as_str(),
                Some(expected),
                "{name} {theme}"
            );
        }
        Ok(())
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

#[test]
fn generator_rejects_invalid_sources_and_computes_contrast() -> anyhow::Result<()> {
    use super::gen_theme::{contrast_ratio, validate_colors};
    let mut source: serde_json_lenient::Value =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    validate_colors(&source)?;
    source["version"] = 2.into();
    assert!(validate_colors(&source).is_err());
    assert!((contrast_ratio("#ffffff", "#000000")? - 21.0).abs() < 0.001);
    assert!(contrast_ratio("invalid", "#000000").is_err());
    Ok(())
}
