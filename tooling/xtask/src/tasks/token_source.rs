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

#[test]
fn contrast_composites_translucent_foreground() -> anyhow::Result<()> {
    use super::gen_theme::contrast_ratio;
    let ratio = contrast_ratio("#00000080", "#ffffff")?;
    assert!((ratio - 4.004).abs() < 0.01);
    assert!(contrast_ratio("#000000", "#ffffff80").is_err());
    Ok(())
}

#[test]
fn generator_rejects_duplicate_names_missing_themes_and_invalid_colors() -> anyhow::Result<()> {
    use super::gen_theme::validate_colors;
    let source: serde_json_lenient::Value =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let mut duplicate = source.clone();
    duplicate["color"]["tokens"][1]["name"] = duplicate["color"]["tokens"][0]["name"].clone();
    assert!(validate_colors(&duplicate).is_err());
    let mut missing = source.clone();
    missing["color"]["tokens"][0]["value"]
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("missing theme values"))?
        .remove("daymoon");
    assert!(validate_colors(&missing).is_err());
    let mut invalid = source;
    invalid["color"]["tokens"][0]["value"]["daymoon"] = "#abcdef00ff".into();
    assert!(validate_colors(&invalid).is_err());
    Ok(())
}

#[test]
fn generated_theme_has_expected_variants_and_colors() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let extensions = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    let theme = super::gen_theme::generate_theme(&source, &extensions)?;
    let themes = theme["themes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing themes"))?;
    assert_eq!(themes.len(), 4);
    assert_eq!(themes[0]["name"], "Moon Nocturne");
    assert_eq!(themes[1]["name"], "Moon Daymoon");
    assert_eq!(themes[2]["name"], "Moon Eclipse");
    assert_eq!(themes[3]["name"], "Moon Nocturne Translucent");
    assert_eq!(themes[1]["style"]["moon.accent.agent.pressed"], "#865a1b");
    assert_eq!(themes[0]["style"]["editor.background"], "#10131c");
    Ok(())
}

#[test]
fn generated_constants_include_values_and_easing() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let extensions = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    let constants = super::gen_theme::generate_constants(&source, &extensions)?;
    assert!(constants.contains("pub const RADIUS_MD: f32 = 6.0;"));
    assert!(constants.contains("pub const DURATION_QUICK: u64 = 90;"));
    assert!(constants.contains("pub const EASING_DRIFT: [f32; 4]"));
    Ok(())
}

#[test]
fn contrast_report_rejects_low_contrast() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let extensions = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    let mut theme = super::gen_theme::generate_theme(&source, &extensions)?;
    assert!(super::gen_theme::contrast_report(&theme).is_ok());
    theme["themes"][1]["style"]["moon.text.on_accent"] = "#5468cf".into();
    assert!(super::gen_theme::contrast_report(&theme).is_err());
    Ok(())
}

#[test]
fn coverage_rejects_unmapped_semantic_tokens() -> anyhow::Result<()> {
    let mut source: serde_json_lenient::Value =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    super::gen_theme::validate_coverage(&source)?;
    source["color"]["tokens"][0]["name"] = "unmapped-new-token".into();
    assert!(super::gen_theme::validate_coverage(&source).is_err());
    Ok(())
}

#[test]
fn consumer_check_rejects_unlisted_keys() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let extensions = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    let mut theme = super::gen_theme::generate_theme(&source, &extensions)?;
    let consumer_source = include_str!("../../../../crates/settings_content/src/theme.rs");
    super::gen_theme::validate_consumers(&theme, consumer_source)?;
    assert!(super::gen_theme::validate_consumers(&theme, "").is_err());
    theme["themes"][0]["style"]["moon.unknown"] = "#000000".into();
    assert!(super::gen_theme::validate_consumers(&theme, consumer_source).is_err());
    Ok(())
}

#[test]
fn generator_rejects_invalid_extensions() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let mut extensions: serde_json_lenient::Value = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    extensions["tokens"][0]["value"]["daymoon"] = "#oops".into();
    assert!(super::gen_theme::generate_theme(&source, &extensions).is_err());
    Ok(())
}

#[test]
fn generated_theme_keeps_legacy_keys() -> anyhow::Result<()> {
    let source =
        serde_json_lenient::from_str(include_str!("../../../../assets/design-tokens/tokens.json"))?;
    let extensions = serde_json_lenient::from_str(include_str!(
        "../../../../assets/design-tokens/moon-extensions.json"
    ))?;
    let mut theme = super::gen_theme::generate_theme(&source, &extensions)?;
    super::gen_theme::validate_legacy_keys(&theme)?;
    theme["themes"][0]["style"]
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("missing style"))?
        .remove("panel.background");
    assert!(super::gen_theme::validate_legacy_keys(&theme).is_err());
    let mut theme = super::gen_theme::generate_theme(&source, &extensions)?;
    theme["themes"][1]["style"]["syntax"]
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("missing syntax"))?
        .remove("selector");
    assert!(super::gen_theme::validate_legacy_keys(&theme).is_err());
    Ok(())
}
