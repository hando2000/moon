const MAPPINGS: &[(&str, &str)] = &[
    ("background", "surface-app"),
    ("title_bar.background", "surface-app"),
    ("status_bar.background", "surface-app"),
    ("editor.background", "surface-editor"),
    ("editor.gutter.background", "surface-editor"),
    ("surface.background", "surface-panel"),
    ("elevated_surface.background", "surface-elevated"),
    ("text", "text-primary"),
    ("text.muted", "text-secondary"),
    ("text.placeholder", "text-tertiary"),
    ("text.disabled", "text-disabled"),
    ("link_text.hover", "text-link"),
    ("border.variant", "border-subtle"),
    ("border", "border-default"),
    ("border.selected", "border-strong"),
    ("border.focused", "border-focus"),
    ("element.background", "element-background"),
    ("element.hover", "element-hover"),
    ("element.active", "element-active"),
    ("element.selected", "element-selected"),
    ("element.disabled", "element-disabled"),
    ("ghost_element.hover", "ghost-hover"),
    ("ghost_element.active", "ghost-active"),
    ("ghost_element.selected", "ghost-selected"),
    ("success", "status-success"),
    ("success.background", "status-success-bg"),
    ("warning", "status-warning"),
    ("warning.background", "status-warning-bg"),
    ("error", "status-error"),
    ("error.background", "status-error-bg"),
    ("info", "status-info"),
    ("info.background", "status-info-bg"),
    ("editor.active_line.background", "editor-active-line"),
    ("editor.line_number", "editor-line-number"),
    ("editor.active_line_number", "editor-line-number-active"),
    ("editor.indent_guide", "editor-indent-guide"),
    ("editor.indent_guide_active", "editor-indent-guide-active"),
    ("editor.wrap_guide", "editor-wrap-guide"),
    ("editor.invisible", "editor-invisible"),
    ("search.match_background", "editor-match"),
    ("search.active_match_background", "editor-match-active"),
    ("version_control.added", "diff-added"),
    ("version_control.deleted", "diff-removed"),
    ("version_control.modified", "diff-modified"),
    ("created", "diff-added"),
    ("created.background", "diff-added-bg"),
    ("deleted", "diff-removed"),
    ("deleted.background", "diff-removed-bg"),
    ("modified", "diff-modified"),
    ("modified.background", "diff-modified-bg"),
    ("scrollbar.thumb.background", "scrollbar-thumb"),
    ("scrollbar.thumb.hover_background", "scrollbar-thumb-hover"),
    ("moon.accent.human", "accent-human"),
    ("moon.accent.human.hover", "accent-human-hover"),
    ("moon.accent.human.text", "accent-human-text"),
    ("moon.accent.human.subtle", "accent-human-subtle"),
    ("moon.accent.human.pressed", "accent-human-pressed"),
    ("moon.accent.agent", "accent-agent"),
    ("moon.accent.agent.hover", "accent-agent-hover"),
    ("moon.accent.agent.text", "accent-agent-text"),
    ("moon.accent.agent.subtle", "accent-agent-subtle"),
    ("moon.accent.agent.glow", "accent-agent-glow"),
    ("moon.accent.agent.pressed", "accent-agent-pressed"),
    ("moon.text.on_accent", "text-on-accent"),
    ("moon.text.on_agent", "text-on-agent"),
    ("moon.diff.agent", "diff-agent"),
    ("moon.diff.agent.bg", "diff-agent-bg"),
    ("moon.syntax.predictive", "syntax-predictive"),
    ("moon.ghost.selected.inactive", "ghost-selected-inactive"),
    ("moon.focus.glow", "focus-glow"),
    ("moon.border.control", "border-control"),
    ("moon.surface.sunken", "surface-sunken"),
    ("moon.surface.panel", "surface-panel"),
    ("moon.surface.elevated", "surface-elevated"),
    ("moon.surface.overlay", "surface-overlay"),
    ("moon.scrim.default", "scrim-default"),
    ("moon.scrim.eclipse", "scrim-eclipse"),
    ("moon.agent.cursor", "editor-agent-cursor"),
    ("moon.rim_light.start", "rim-light-start"),
    ("moon.rim_light.end", "rim-light-end"),
    ("moon.terminator.light", "terminator-light"),
    ("moon.terminator.dark", "terminator-dark"),
    ("moon.shadow.color", "shadow-color"),
    ("moon.border_width", "border-width"),
    ("moon.focus_glow_blur", "focus-glow-blur"),
];

// Legacy keys without dedicated semantic tokens use the closest token for their role.
const LEGACY: &[(&str, &str, &str)] = &[
    (
        "panel.background",
        "surface-panel",
        "closest surface-panel role",
    ),
    (
        "tab.inactive_background",
        "surface-panel",
        "closest surface-panel role",
    ),
    (
        "tab_bar.background",
        "surface-panel",
        "closest surface-panel role",
    ),
    (
        "editor.subheader.background",
        "surface-panel",
        "closest surface-panel role",
    ),
    (
        "tab.active_background",
        "surface-editor",
        "closest surface-editor role",
    ),
    (
        "toolbar.background",
        "surface-editor",
        "closest surface-editor role",
    ),
    (
        "panel.overlay_background",
        "surface-elevated",
        "closest surface-elevated role",
    ),
    (
        "panel.overlay_hover",
        "element-hover",
        "closest element-hover role",
    ),
    (
        "text.accent",
        "accent-human-text",
        "closest accent-human-text role",
    ),
    (
        "icon.accent",
        "accent-human-text",
        "closest accent-human-text role",
    ),
    (
        "renamed",
        "accent-human-text",
        "closest accent-human-text role",
    ),
    (
        "renamed.border",
        "accent-human-text",
        "closest accent-human-text role",
    ),
    (
        "editor.foreground",
        "text-primary",
        "closest text-primary role",
    ),
    ("icon", "text-primary", "closest text-primary role"),
    (
        "icon.muted",
        "text-secondary",
        "closest text-secondary role",
    ),
    ("hint", "text-secondary", "closest text-secondary role"),
    (
        "hint.border",
        "text-secondary",
        "closest text-secondary role",
    ),
    (
        "icon.placeholder",
        "text-tertiary",
        "closest text-tertiary role",
    ),
    (
        "editor.hover_line_number",
        "text-tertiary",
        "closest text-tertiary role",
    ),
    (
        "icon.disabled",
        "text-disabled",
        "closest text-disabled role",
    ),
    ("hidden", "text-disabled", "closest text-disabled role"),
    ("ignored", "text-disabled", "closest text-disabled role"),
    ("unreachable", "text-disabled", "closest text-disabled role"),
    (
        "panel.focused_border",
        "border-focus",
        "closest border-focus role",
    ),
    (
        "pane.focused_border",
        "border-focus",
        "closest border-focus role",
    ),
    (
        "drop_target.border",
        "border-focus",
        "closest border-focus role",
    ),
    (
        "border.disabled",
        "border-default",
        "closest border-default role",
    ),
    (
        "element.selection_background",
        "editor-selection",
        "closest editor-selection role",
    ),
    (
        "drop_target.background",
        "ghost-selected",
        "closest ghost-selected role",
    ),
    (
        "editor.highlighted_line.background",
        "ghost-selected",
        "closest ghost-selected role",
    ),
    (
        "editor.document_highlight.read_background",
        "editor-match",
        "closest editor-match role",
    ),
    (
        "editor.document_highlight.write_background",
        "editor-match-active",
        "closest editor-match-active role",
    ),
    (
        "editor.active_wrap_guide",
        "editor-indent-guide-active",
        "closest editor-indent-guide-active role",
    ),
    ("conflict", "status-warning", "closest status-warning role"),
    (
        "conflict.border",
        "status-warning",
        "closest status-warning role",
    ),
    (
        "warning.border",
        "status-warning",
        "closest status-warning role",
    ),
    (
        "conflict.background",
        "status-warning-bg",
        "closest status-warning-bg role",
    ),
    ("created.border", "diff-added", "closest diff-added role"),
    (
        "deleted.border",
        "diff-removed",
        "closest diff-removed role",
    ),
    (
        "modified.border",
        "diff-modified",
        "closest diff-modified role",
    ),
    (
        "version_control.word_added",
        "diff-added-bg",
        "closest diff-added-bg role",
    ),
    (
        "version_control.conflict_marker.ours",
        "diff-added-bg",
        "closest diff-added-bg role",
    ),
    (
        "version_control.word_deleted",
        "diff-removed-bg",
        "closest diff-removed-bg role",
    ),
    (
        "version_control.conflict_marker.theirs",
        "accent-human-subtle",
        "closest accent-human-subtle role",
    ),
    (
        "renamed.background",
        "accent-human-subtle",
        "closest accent-human-subtle role",
    ),
    ("error.border", "status-error", "closest status-error role"),
    (
        "success.border",
        "status-success",
        "closest status-success role",
    ),
    ("info.border", "status-info", "closest status-info role"),
    (
        "hidden.background",
        "element-disabled",
        "closest element-disabled role",
    ),
    (
        "ignored.background",
        "element-disabled",
        "closest element-disabled role",
    ),
    (
        "unreachable.background",
        "element-disabled",
        "closest element-disabled role",
    ),
    (
        "hidden.border",
        "border-subtle",
        "closest border-subtle role",
    ),
    (
        "ignored.border",
        "border-subtle",
        "closest border-subtle role",
    ),
    (
        "unreachable.border",
        "border-subtle",
        "closest border-subtle role",
    ),
    (
        "hint.background",
        "element-background",
        "closest element-background role",
    ),
    (
        "predictive",
        "syntax-predictive",
        "closest syntax-predictive role",
    ),
    (
        "predictive.border",
        "syntax-predictive",
        "closest syntax-predictive role",
    ),
    (
        "predictive.background",
        "accent-agent-subtle",
        "closest accent-agent-subtle role",
    ),
    (
        "title_bar.inactive_background",
        "surface-app",
        "closest surface-app role",
    ),
];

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
    fn parse(color: &str) -> Result<([f64; 3], f64)> {
        if !color.is_ascii() || !color.starts_with('#') || !matches!(color.len(), 7 | 9) {
            bail!("expected RGB or RGBA color");
        }
        let mut channels = [0.0; 3];
        for (channel, index) in channels.iter_mut().zip([1, 3, 5]) {
            *channel = f64::from(u8::from_str_radix(&color[index..index + 2], 16)?) / 255.0;
        }
        let alpha = if color.len() == 9 {
            f64::from(u8::from_str_radix(&color[7..9], 16)?) / 255.0
        } else {
            1.0
        };
        Ok((channels, alpha))
    }
    fn luminance(channels: [f64; 3]) -> f64 {
        channels
            .into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(channel, weight)| {
                let linear = if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                };
                weight * linear
            })
            .sum()
    }
    let (mut foreground, alpha) = parse(foreground)?;
    let (background, background_alpha) = parse(background)?;
    if background_alpha != 1.0 {
        bail!("contrast background must be opaque");
    }
    for (foreground, background) in foreground.iter_mut().zip(background) {
        *foreground = *foreground * alpha + background * (1.0 - alpha);
    }
    let foreground = luminance(foreground);
    let background = luminance(background);
    Ok((foreground.max(background) + 0.05) / (foreground.min(background) + 0.05))
}

pub(crate) fn generate_theme(source: &Value, extensions: &Value) -> Result<Value> {
    use serde_json_lenient::{Map, json};
    validate_colors(source)?;
    if extensions["version"].as_u64() != Some(1) {
        bail!("unsupported extension version");
    }
    let tokens = source["color"]["tokens"]
        .as_array()
        .context("missing color tokens")?;
    let extra = extensions["tokens"]
        .as_array()
        .context("missing extension tokens")?;
    let pattern = Regex::new(r"^[a-z][a-z0-9]*(-[a-z0-9]+)*$")?;
    let color_pattern = Regex::new(r"^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$")?;
    let mut names = HashSet::new();
    for token in tokens.iter().chain(extra) {
        let name = token["name"].as_str().context("missing token name")?;
        if !pattern.is_match(name) || !names.insert(name) {
            bail!("invalid or duplicate token: {name}");
        }
    }
    for token in extra {
        let name = token["name"].as_str().context("missing extension name")?;
        if token["source"].as_str().is_none_or(str::is_empty) {
            bail!("missing source for {name}");
        }
        if matches!(
            name,
            "scrim-default" | "scrim-eclipse" | "accent-human-pressed" | "accent-agent-pressed"
        ) {
            let colors = token["value"]
                .as_object()
                .context("missing extension colors")?;
            if colors.len() != 3 {
                bail!("expected three theme colors for {name}");
            }
            for theme in ["nocturne", "daymoon", "eclipse"] {
                let color = colors
                    .get(theme)
                    .and_then(Value::as_str)
                    .context("missing extension color")?;
                if !color_pattern.is_match(color) {
                    bail!("invalid extension color for {name} ({theme})");
                }
            }
        }
    }
    let lookup = |name: &str, theme: &str| -> Result<Value> {
        let token = tokens
            .iter()
            .chain(extra)
            .find(|token| token["name"] == name)
            .with_context(|| format!("missing token {name}"))?;
        let value = &token["value"];
        let value = if value.is_object() {
            &value[theme]
        } else {
            value
        };
        if value.is_null() {
            bail!("missing {theme} value for {name}");
        }
        Ok(value.clone())
    };
    let mut themes = Vec::new();
    // G10 will rename these themes and migrate saved settings.
    for (theme, name, appearance) in [
        ("nocturne", "Moon Dark", "dark"),
        ("daymoon", "Moon Light", "light"),
        ("eclipse", "Moon Eclipse", "dark"),
        ("nocturne", "Moon Dark Translucent", "dark"),
    ] {
        let mut style = Map::new();
        for &(key, token) in MAPPINGS {
            style.insert(key.into(), lookup(token, theme)?);
        }
        for &(key, token, _) in LEGACY {
            style.insert(key.into(), lookup(token, theme)?);
        }
        for key in [
            "border.transparent",
            "ghost_element.background",
            "ghost_element.disabled",
            "scrollbar.thumb.border",
            "scrollbar.track.background",
            "scrollbar.track.border",
        ] {
            style.insert(key.into(), json!("#00000000"));
        }
        style.insert("background.appearance".into(), json!("opaque"));
        let mut syntax = Map::new();
        for token in tokens {
            let token_name = token["name"].as_str().context("missing name")?;
            if let Some(name) = token_name.strip_prefix("syntax-") {
                let name = name
                    .replace("comment-doc", "comment.doc")
                    .replace("string-escape", "string.escape")
                    .replace("string-regex", "string.regex")
                    .replace("variable-special", "variable.special")
                    .replace("emphasis-strong", "emphasis.strong")
                    .replace('-', "_");
                syntax.insert(name, json!({"color": lookup(token_name, theme)?}));
            }
        }
        for (key, token) in [
            ("embedded", "syntax-variable"),
            ("primary", "syntax-variable"),
            ("enum", "syntax-type"),
            ("variant", "syntax-constant"),
            ("hint", "syntax-comment"),
            ("selector", "syntax-keyword"),
            ("selector.pseudo", "syntax-keyword"),
            ("punctuation.bracket", "syntax-punctuation"),
            ("punctuation.delimiter", "syntax-punctuation"),
            ("punctuation.list_marker", "syntax-punctuation"),
            ("punctuation.markup", "syntax-punctuation"),
            ("punctuation.special", "syntax-punctuation"),
            ("string.special", "syntax-string"),
            ("string.special.symbol", "syntax-string"),
            ("text.literal", "syntax-string"),
        ] {
            syntax.insert(key.into(), json!({"color": lookup(token, theme)?}));
        }
        let mut elevation = vec![json!("none")];
        for shadow in source["shadow"]["tokens"]
            .as_array()
            .context("missing shadows")?
        {
            let value = shadow["value"][theme]
                .as_str()
                .context("missing shadow value")?;
            elevation.push(json!(value));
        }
        style.insert("moon.elevation".into(), json!(elevation));
        // Fixed primitive palette for terminal ANSI and collaborator colors.
        let palette = [
            ("black", "mare-900"),
            ("red", "solarflare-500"),
            ("green", "earthshine-500"),
            ("yellow", "harvest-500"),
            ("blue", "selene-500"),
            ("magenta", "nebula-500"),
            ("cyan", "aurora-500"),
            ("white", "regolith-100"),
        ];
        let mut accents = Vec::new();
        let mut players = vec![
            json!({"cursor": lookup("editor-cursor", theme)?, "background": lookup("editor-cursor", theme)?, "selection": lookup("editor-selection", theme)?}),
        ];
        for (color_name, token_name) in palette {
            let color = lookup(token_name, theme)?;
            for prefix in ["", "bright_", "dim_"] {
                style.insert(format!("terminal.ansi.{prefix}{color_name}"), color.clone());
            }
            if color_name != "black" && color_name != "white" {
                accents.push(color.clone());
                let color_text = color.as_str().context("invalid primitive color")?;
                players.push(json!({"cursor":color, "background":color, "selection":format!("{color_text}3d")}));
            }
        }
        style.insert(
            "terminal.background".into(),
            lookup("surface-editor", theme)?,
        );
        style.insert("terminal.foreground".into(), lookup("text-primary", theme)?);
        style.insert(
            "terminal.bright_foreground".into(),
            lookup("text-primary", theme)?,
        );
        style.insert(
            "terminal.dim_foreground".into(),
            lookup("text-secondary", theme)?,
        );
        style.insert("accents".into(), json!(accents));
        style.insert("players".into(), json!(players));
        style.insert("syntax".into(), Value::Object(syntax));
        if name.ends_with("Translucent") {
            style.insert("background.appearance".into(), json!("transparent"));
            for key in [
                "background",
                "title_bar.background",
                "status_bar.background",
                "surface.background",
                "elevated_surface.background",
            ] {
                let color = style.get_mut(key).context("missing translucent surface")?;
                let opaque = color.as_str().context("invalid surface")?;
                *color = json!(format!("{opaque}e6"));
            }
        }
        themes.push(json!({"name": name, "appearance": appearance, "style": style}));
    }
    Ok(
        json!({"$comment":"generated by cargo xtask gen-theme from assets/design-tokens; do not edit", "name":"Moon", "author":"Moon", "themes":themes}),
    )
}

pub(crate) fn generate_constants(source: &Value, extensions: &Value) -> Result<String> {
    use std::fmt::Write;
    let mut output = String::from(
        "//! Design constants generated from Moon tokens.\n// Generated by cargo xtask gen-theme; do not edit.\n\n",
    );
    for (group, suffix, kind) in [
        ("spacing", "px", "f32"),
        ("radius", "px", "f32"),
        ("duration", "ms", "u64"),
    ] {
        for token in source[group]["tokens"]
            .as_array()
            .with_context(|| format!("missing {group} tokens"))?
        {
            let name = token["name"]
                .as_str()
                .context("missing token name")?
                .replace('-', "_")
                .to_uppercase();
            let value = token["value"]
                .as_str()
                .context("missing token value")?
                .strip_suffix(suffix)
                .context("invalid unit")?;
            let value: u64 = value.parse()?;
            writeln!(
                output,
                "/// {}",
                token["usage"].as_str().unwrap_or("Design token.")
            )?;
            if kind == "f32" {
                writeln!(output, "pub const {name}: f32 = {value}.0;")?;
            } else {
                writeln!(output, "pub const {name}: u64 = {value};")?;
            }
        }
    }
    let easings = source["easing"]["tokens"]
        .as_array()
        .context("missing easings")?;
    let drift = extensions["tokens"]
        .as_array()
        .context("missing extensions")?
        .iter()
        .find(|token| token["name"] == "easing-drift")
        .context("missing drift")?;
    for token in easings.iter().chain(std::iter::once(drift)) {
        let name = token["name"]
            .as_str()
            .context("missing easing name")?
            .replace('-', "_")
            .to_uppercase();
        let values = token["value"].as_array().context("missing easing values")?;
        if values.len() != 4 {
            bail!("invalid easing {name}");
        }
        let values = values
            .iter()
            .map(|value| {
                value
                    .as_f64()
                    .map(|number| format!("{number:?}"))
                    .context("invalid easing value")
            })
            .collect::<Result<Vec<_>>>()?;
        writeln!(output, "/// Cubic Bézier control points for {name}.")?;
        writeln!(
            output,
            "pub const {name}: [f32; 4] = [{}];",
            values.join(", ")
        )?;
    }
    for group in source["type"]["groups"]
        .as_array()
        .context("missing type groups")?
    {
        for style in group["styles"].as_array().context("missing type styles")? {
            let name = style["name"]
                .as_str()
                .context("missing type name")?
                .replace('-', "_")
                .to_uppercase();
            for (key, suffix, unit) in [
                ("fontSize", "FONT_SIZE", "px"),
                ("lineHeight", "LINE_HEIGHT", "px"),
                ("letterSpacing", "LETTER_SPACING", "em"),
            ] {
                let Some(value) = style[key].as_str() else {
                    continue;
                };
                let value = value
                    .strip_suffix(unit)
                    .context("invalid type unit")?
                    .parse::<f32>()?;
                writeln!(output, "/// {key} for the {name} type style, in {unit}.")?;
                writeln!(output, "pub const {name}_{suffix}: f32 = {value:?};")?;
            }
            let weight = style["fontWeight"]
                .as_u64()
                .context("missing font weight")?;
            writeln!(output, "/// Font weight for the {name} type style.")?;
            writeln!(output, "pub const {name}_FONT_WEIGHT: u16 = {weight};")?;
        }
    }
    Ok(output)
}

pub fn run_generate() -> Result<()> {
    use std::fs;
    use std::path::Path;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source: Value = serde_json_lenient::from_str(&fs::read_to_string(
        root.join("assets/design-tokens/tokens.json"),
    )?)?;
    let extensions: Value = serde_json_lenient::from_str(&fs::read_to_string(
        root.join("assets/design-tokens/moon-extensions.json"),
    )?)?;
    let mut theme = serde_json_lenient::to_string_pretty(&generate_theme(&source, &extensions)?)?;
    theme.push('\n');
    fs::write(root.join("assets/themes/moon/moon.json"), theme)?;
    fs::write(
        root.join("crates/theme/src/styles/moon_generated.rs"),
        generate_constants(&source, &extensions)?,
    )?;
    Ok(())
}

pub(crate) fn contrast_report(theme: &Value) -> Result<String> {
    use std::fmt::Write;
    let mut report = String::from(
        "# Moon contrast report\n\n| Theme | Foreground | Background | Ratio | Minimum |\n| --- | --- | --- | ---: | ---: |\n",
    );
    let themes = theme["themes"].as_array().context("missing themes")?;
    let mut failed = false;
    for theme in themes.iter().take(3) {
        let name = theme["name"].as_str().context("missing theme name")?;
        let style = &theme["style"];
        for (foreground, background, minimum) in [
            ("text", "background", 4.5),
            ("text.muted", "moon.surface.panel", 4.5),
            ("moon.text.on_accent", "moon.accent.human", 4.5),
            ("moon.text.on_agent", "moon.accent.agent", 4.5),
            ("moon.border.control", "moon.surface.panel", 3.0),
        ] {
            let foreground_color = style[foreground].as_str().context("missing foreground")?;
            let background_color = style[background].as_str().context("missing background")?;
            let ratio = contrast_ratio(foreground_color, background_color)?;
            writeln!(
                report,
                "| {name} | {foreground} | {background} | {ratio:.2} | {minimum:.1} |"
            )?;
            failed |= ratio < minimum;
        }
    }
    if failed {
        bail!("contrast check failed:\n{report}");
    }
    Ok(report)
}

pub fn run_check() -> Result<()> {
    use std::fs;
    use std::path::Path;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source: Value = serde_json_lenient::from_str(&fs::read_to_string(
        root.join("assets/design-tokens/tokens.json"),
    )?)?;
    let extensions: Value = serde_json_lenient::from_str(&fs::read_to_string(
        root.join("assets/design-tokens/moon-extensions.json"),
    )?)?;
    validate_coverage(&source)?;
    let theme = generate_theme(&source, &extensions)?;
    validate_legacy_keys(&theme)?;
    let mut expected_theme = serde_json_lenient::to_string_pretty(&theme)?;
    expected_theme.push('\n');
    for (path, expected) in [
        ("assets/themes/moon/moon.json", expected_theme),
        (
            "crates/theme/src/styles/moon_generated.rs",
            generate_constants(&source, &extensions)?,
        ),
    ] {
        if fs::read_to_string(root.join(path))? != expected {
            bail!("{path} is stale; run cargo xtask gen-theme");
        }
    }
    let mut code = String::new();
    read_rust_sources(&root.join("crates"), &mut code)?;
    read_rust_sources(&root.join("agents"), &mut code)?;
    validate_consumers(&theme, &code)?;
    let report = contrast_report(&theme)?;
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    fs::create_dir_all(target.join("tokens"))?;
    fs::write(target.join("tokens/contrast-report.md"), report)?;
    Ok(())
}

pub(crate) fn validate_legacy_keys(theme: &Value) -> Result<()> {
    let reference: Value = serde_json_lenient::from_str(include_str!("moon_legacy_keys.json"))?;
    let themes = theme["themes"].as_array().context("missing themes")?;
    for (name, keys) in reference.as_object().context("missing legacy reference")? {
        let variant = themes
            .iter()
            .find(|variant| variant["name"] == name.as_str())
            .with_context(|| format!("missing legacy theme {name}"))?;
        let style = variant["style"].as_object().context("missing style")?;
        for (group, object) in [
            ("style", style),
            (
                "syntax",
                style
                    .get("syntax")
                    .and_then(Value::as_object)
                    .context("missing syntax")?,
            ),
        ] {
            for key in keys[group].as_array().context("missing reference keys")? {
                let key = key.as_str().context("invalid reference key")?;
                if object.get(key).is_none_or(Value::is_null) {
                    bail!("{name}: missing {group} key {key}");
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_coverage(source: &Value) -> Result<()> {
    let tokens = source["color"]["tokens"]
        .as_array()
        .context("missing color tokens")?;
    for token in tokens {
        if !token["value"].is_object() {
            continue;
        }
        let name = token["name"].as_str().context("missing token name")?;
        // Inverse text is reserved for future inverse surfaces.
        let covered = MAPPINGS.iter().any(|(_, mapped)| *mapped == name)
            || name.starts_with("syntax-")
            || matches!(name, "editor-cursor" | "editor-selection" | "text-inverse");
        if !covered {
            bail!("unmapped semantic color token: {name}");
        }
    }
    Ok(())
}

// G10 must implement these readers and remove this list.
const PENDING_CONSUMER: &[&str] = &[
    "moon.accent.agent",
    "moon.accent.agent.glow",
    "moon.accent.agent.hover",
    "moon.accent.agent.pressed",
    "moon.accent.agent.subtle",
    "moon.accent.agent.text",
    "moon.accent.human",
    "moon.accent.human.hover",
    "moon.accent.human.pressed",
    "moon.accent.human.subtle",
    "moon.accent.human.text",
    "moon.agent.cursor",
    "moon.border.control",
    "moon.border_width",
    "moon.diff.agent",
    "moon.diff.agent.bg",
    "moon.elevation",
    "moon.focus.glow",
    "moon.focus_glow_blur",
    "moon.ghost.selected.inactive",
    "moon.rim_light.end",
    "moon.rim_light.start",
    "moon.scrim.default",
    "moon.scrim.eclipse",
    "moon.shadow.color",
    "moon.surface.elevated",
    "moon.surface.overlay",
    "moon.surface.panel",
    "moon.surface.sunken",
    "moon.syntax.predictive",
    "moon.terminator.dark",
    "moon.terminator.light",
    "moon.text.on_accent",
    "moon.text.on_agent",
];

pub(crate) fn validate_consumers(theme: &Value, code: &str) -> Result<()> {
    let themes = theme["themes"].as_array().context("missing themes")?;
    let mut pending = std::collections::BTreeSet::new();
    for theme in themes {
        let style = theme["style"].as_object().context("missing style")?;
        for key in style.keys().filter(|key| key.starts_with("moon.")) {
            if code.contains(&format!("\"{key}\"")) {
                continue;
            }
            if !PENDING_CONSUMER.contains(&key.as_str()) {
                bail!("missing consumer for {key}");
            }
            pending.insert(key);
        }
    }
    if !pending.is_empty() {
        eprintln!(
            "Pending consumers (G10): {}",
            pending
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

fn read_rust_sources(directory: &std::path::Path, output: &mut String) -> Result<()> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            read_rust_sources(&entry.path(), output)?;
        } else if kind.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "rs")
        {
            output.push_str(&std::fs::read_to_string(entry.path())?);
            output.push('\n');
        }
    }
    Ok(())
}
