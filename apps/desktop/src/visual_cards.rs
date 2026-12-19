use anyhow::{Context as _, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A golden fails when more than this fraction of its pixels differ from the capture.
pub const MAX_DIFF_RATIO: f64 = 0.01;

pub const UPDATE_BASELINES_VARIABLES: [&str; 2] = ["UPDATE_BASELINES", "UPDATE_BASELINE"];

pub fn diff_ratio(diff_pixel_count: u64, total_pixels: u64) -> f64 {
    if total_pixels == 0 {
        // An empty capture means nothing rendered, which must never pass.
        return 1.0;
    }
    diff_pixel_count as f64 / total_pixels as f64
}

pub fn within_diff_threshold(diff_pixel_count: u64, total_pixels: u64) -> bool {
    diff_ratio(diff_pixel_count, total_pixels) <= MAX_DIFF_RATIO
}

pub fn golden_path(
    baseline_root: &Path,
    card_name: &str,
    cell_id: &str,
    theme_slug: &str,
) -> PathBuf {
    baseline_root
        .join(card_name)
        .join(format!("{cell_id}-{theme_slug}.png"))
}

pub fn update_baselines_requested(lookup: impl Fn(&str) -> Option<OsString>) -> bool {
    UPDATE_BASELINES_VARIABLES
        .iter()
        .any(|variable| lookup(variable).is_some_and(|value| !value.is_empty() && value != "0"))
}

/// `--card` wins over the environment so `make visual CARD=...` can be overridden per run.
pub fn requested_card_name(
    arguments: impl IntoIterator<Item = String>,
    environment_value: Option<String>,
) -> Result<Option<String>> {
    let mut arguments = arguments.into_iter();
    let mut from_arguments = None;
    while let Some(argument) = arguments.next() {
        if argument == "--card" {
            let value = arguments
                .next()
                .context("`--card` needs a card name, for example `--card Button`")?;
            from_arguments = Some(value);
        } else if let Some(value) = argument.strip_prefix("--card=") {
            from_arguments = Some(value.to_string());
        }
    }
    Ok(from_arguments
        .or(environment_value)
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty()))
}

pub fn select_cards<'a, Card>(
    cards: &'a [Card],
    card_name: impl Fn(&Card) -> &str,
    requested: Option<&str>,
) -> Result<Vec<&'a Card>> {
    let Some(requested) = requested else {
        return Ok(cards.iter().collect());
    };
    match cards
        .iter()
        .find(|card| card_name(card).eq_ignore_ascii_case(requested))
    {
        Some(card) => Ok(vec![card]),
        None => {
            let known_cards = cards
                .iter()
                .map(|card| card_name(card))
                .collect::<Vec<_>>()
                .join(", ");
            bail!("unknown visual card `{requested}`; known cards: {known_cards}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_ratio_threshold_is_one_percent_inclusive() {
        assert!(within_diff_threshold(0, 10_000));
        assert!(within_diff_threshold(100, 10_000));
        assert!(!within_diff_threshold(101, 10_000));
        assert!(!within_diff_threshold(0, 0));
        assert_eq!(diff_ratio(25, 100), 0.25);
    }

    #[test]
    fn golden_path_is_card_folder_with_cell_and_theme() {
        let path = golden_path(Path::new("fixtures"), "Button", "primary", "daymoon");
        assert_eq!(path, Path::new("fixtures/Button/primary-daymoon.png"));
    }

    #[test]
    fn update_baselines_accepts_new_and_legacy_names() {
        let lookup_for = |name: &'static str, value: &'static str| {
            move |variable: &str| (variable == name).then(|| OsString::from(value))
        };
        assert!(update_baselines_requested(lookup_for(
            "UPDATE_BASELINES",
            "1"
        )));
        assert!(update_baselines_requested(lookup_for(
            "UPDATE_BASELINE",
            "1"
        )));
        assert!(!update_baselines_requested(lookup_for(
            "UPDATE_BASELINES",
            "0"
        )));
        assert!(!update_baselines_requested(lookup_for(
            "UPDATE_BASELINES",
            ""
        )));
        assert!(!update_baselines_requested(|_| None));
    }

    #[test]
    fn card_name_comes_from_flag_then_environment() -> Result<()> {
        let arguments = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            requested_card_name(arguments(&["--card", "Button"]), Some("Toast".into()))?,
            Some("Button".into())
        );
        assert_eq!(
            requested_card_name(arguments(&["--card=Dialog"]), None)?,
            Some("Dialog".into())
        );
        assert_eq!(
            requested_card_name(arguments(&[]), Some("Toast".into()))?,
            Some("Toast".into())
        );
        assert_eq!(requested_card_name(arguments(&[]), Some(" ".into()))?, None);
        assert_eq!(requested_card_name(arguments(&[]), None)?, None);
        assert!(requested_card_name(arguments(&["--card"]), None).is_err());
        Ok(())
    }

    #[test]
    fn select_cards_filters_by_name_and_lists_known_cards() -> Result<()> {
        let cards = ["PhaseLoader", "Button"];
        assert_eq!(select_cards(&cards, |card: &&str| *card, None)?.len(), 2);
        assert_eq!(
            select_cards(&cards, |card: &&str| *card, Some("button"))?,
            vec![&"Button"]
        );
        let error = select_cards(&cards, |card: &&str| *card, Some("Splash"))
            .err()
            .context("unknown card must fail")?;
        assert_eq!(
            error.to_string(),
            "unknown visual card `Splash`; known cards: PhaseLoader, Button"
        );
        Ok(())
    }
}
