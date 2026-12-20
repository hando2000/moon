use anyhow::{Context as _, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A golden fails when more than this fraction of its pixels differ from the capture.
pub const MAX_DIFF_RATIO: f64 = 0.01;

/// The three Moon themes every card cell is captured in, by golden file suffix.
#[cfg_attr(not(test), allow(dead_code))]
pub const CARD_THEME_SLUGS: [&str; 3] = ["daymoon", "eclipse", "nocturne"];

/// How a card of the design artifact is held to its design.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardCoverage {
    /// Cells of the runner's card with this name, captured in all three themes.
    Golden(&'static str),
    /// Not a single rendered surface; the reason says what checks it instead.
    Elsewhere(&'static str),
}

/// Every card in the design artifact (`design/artifact/project/components`), so a new card can't
/// ship without a golden or a stated reason (roadmap phase 7).
#[cfg_attr(not(test), allow(dead_code))]
pub const ARTIFACT_CARDS: &[(&str, CardCoverage)] = &[
    ("AgentAvatar", CardCoverage::Golden("AgentAvatar")),
    ("AgentError", CardCoverage::Golden("AgentError")),
    ("Button", CardCoverage::Golden("Button")),
    ("Chrome", CardCoverage::Golden("Chrome")),
    (
        "Cover",
        CardCoverage::Elsewhere("the artifact's title page, not app UI"),
    ),
    ("Dialog", CardCoverage::Golden("Dialog")),
    ("DiffHunk", CardCoverage::Golden("DiffHunk")),
    (
        "EditorTab",
        CardCoverage::Elsewhere("Chrome/editor-tab and WorkspaceControls tab-bar cells"),
    ),
    ("EmptyState", CardCoverage::Golden("EmptyState")),
    ("Home", CardCoverage::Golden("Home")),
    ("MoonBar", CardCoverage::Golden("MoonBar")),
    ("Onboarding", CardCoverage::Golden("Onboarding")),
    ("OnboardingFlow", CardCoverage::Golden("OnboardingFlow")),
    ("Orbit", CardCoverage::Golden("Orbit")),
    ("PhaseLoader", CardCoverage::Golden("PhaseLoader")),
    ("ProjectPanel", CardCoverage::Golden("ProjectPanel")),
    (
        "ProjectPanelStates",
        CardCoverage::Golden("ProjectPanelStates"),
    ),
    ("ReviewTab", CardCoverage::Golden("ReviewTab")),
    ("SearchPanel", CardCoverage::Golden("SearchPanel")),
    ("Settings", CardCoverage::Golden("Settings")),
    ("Splash", CardCoverage::Golden("Splash")),
    ("SplashStates", CardCoverage::Golden("SplashStates")),
    ("Toast", CardCoverage::Golden("Toast")),
    (
        "Workspace",
        CardCoverage::Elsewhere("workspace_frame_1280x800 and workspace_frame_1440x900 goldens"),
    ),
    (
        "WorkspaceControls",
        CardCoverage::Golden("WorkspaceControls"),
    ),
    (
        "WorkspaceFlows",
        CardCoverage::Elsewhere(
            "motion and focus flows, covered by workspace and panel gpui tests",
        ),
    ),
];

/// Runner cards with no artifact card of their own (designed in the phase 6 screen sheets).
#[cfg_attr(not(test), allow(dead_code))]
pub const CARDS_WITHOUT_ARTIFACT_CARD: &[&str] = &["ContextMenu"];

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
    fn every_golden_card_has_each_cell_in_all_three_themes() -> Result<()> {
        let baseline_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/visual_tests");
        let golden_cards = ARTIFACT_CARDS
            .iter()
            .filter_map(|(_, coverage)| match coverage {
                CardCoverage::Golden(card) => Some(*card),
                CardCoverage::Elsewhere(_) => None,
            })
            .chain(CARDS_WITHOUT_ARTIFACT_CARD.iter().copied());
        for card in golden_cards {
            let folder = baseline_root.join(card);
            let mut cells_by_theme = CARD_THEME_SLUGS.map(|_| Vec::new());
            for entry in std::fs::read_dir(&folder)
                .with_context(|| format!("missing golden folder {}", folder.display()))?
            {
                let file_name = entry?.file_name().to_string_lossy().into_owned();
                let Some(stem) = file_name.strip_suffix(".png") else {
                    continue;
                };
                let Some((cell, theme)) = stem.rsplit_once('-') else {
                    bail!("{card}/{file_name} is not named <cell>-<theme>.png");
                };
                let Some(index) = CARD_THEME_SLUGS.iter().position(|slug| *slug == theme) else {
                    bail!("{card}/{file_name} has an unknown theme `{theme}`");
                };
                cells_by_theme[index].push(cell.to_string());
            }
            for cells in &mut cells_by_theme {
                cells.sort();
            }
            anyhow::ensure!(!cells_by_theme[0].is_empty(), "{card} has no goldens");
            for (theme, cells) in CARD_THEME_SLUGS.iter().zip(&cells_by_theme) {
                anyhow::ensure!(
                    cells == &cells_by_theme[0],
                    "{card}: {theme} goldens {cells:?} differ from daymoon {:?}",
                    cells_by_theme[0]
                );
            }
        }
        Ok(())
    }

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
