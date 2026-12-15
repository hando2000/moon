use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json_lenient::Value;
use std::collections::HashSet;

pub(crate) fn validate_colors(source: &Value) -> Result<()> {
    if source["version"].as_u64() != Some(1) {
        bail!("unsupported token source version");
    }
    let name_pattern = Regex::new(r"^[a-z][a-z0-9]*(-[a-z0-9]+)*$")?;
    let color_pattern = Regex::new(r"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$")?;
    let mut names = HashSet::new();
    let tokens = source["color"]["tokens"]
        .as_array()
        .context("missing color tokens")?;
    for token in tokens {
        let name = token["name"].as_str().context("missing token name")?;
        if !name_pattern.is_match(name) || !names.insert(name) {
            bail!("invalid or duplicate color token: {name}");
        }
        let value = &token["value"];
        if let Some(color) = value.as_str() {
            if !color_pattern.is_match(color) {
                bail!("invalid color for {name}");
            }
        } else {
            let themes = value.as_object().context("expected theme colors")?;
            if themes.len() != 3 {
                bail!("expected three themes for {name}");
            }
            for theme in ["nocturne", "daymoon", "eclipse"] {
                let color = themes
                    .get(theme)
                    .and_then(Value::as_str)
                    .context("missing theme color")?;
                if !color_pattern.is_match(color) {
                    bail!("invalid color for {name} ({theme})");
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn contrast_ratio(foreground: &str, background: &str) -> Result<f64> {
    fn luminance(color: &str) -> Result<f64> {
        if color.len() != 7 || !color.starts_with('#') || !color.is_ascii() {
            bail!("expected opaque RGB color");
        }
        let mut luminance = 0.0;
        for (index, weight) in [(1, 0.2126), (3, 0.7152), (5, 0.0722)] {
            let channel = f64::from(u8::from_str_radix(&color[index..index + 2], 16)?) / 255.0;
            let linear = if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            };
            luminance += weight * linear;
        }
        Ok(luminance)
    }
    let foreground = luminance(foreground)?;
    let background = luminance(background)?;
    Ok((foreground.max(background) + 0.05) / (foreground.min(background) + 0.05))
}
