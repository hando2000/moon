//! The configuration, prompts and skills that ship with Moon (ADR-37).

use std::{cmp::Reverse, sync::LazyLock};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

use crate::{
    config::{ModelTier, Overrides, Setup, SkillText},
    model::{ModelChoice, StudioKind},
};

/// Part of the instructions of every agent run. The person cannot edit it.
pub fn worker_prompt() -> &'static str {
    include_str!("../assets/prompts/worker.md")
}

/// Main Agent's system prompt. The person cannot edit it.
pub fn main_agent_prompt() -> &'static str {
    include_str!("../assets/prompts/main_agent.md")
}

// The file is compiled in, so whether it can be read is settled by the tests, not on someone's Mac.
static SETUP: LazyLock<Setup> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/defaults.json")).expect("defaults.json is valid")
});

/// The seven Studios, the eight agents and Main Agent as Moon ships them.
pub fn setup() -> Setup {
    SETUP.clone()
}

const SKILLS: &[(&str, &str)] = &[
    (
        "split-tasks",
        include_str!("../assets/skills/split-tasks/SKILL.md"),
    ),
    ("tdd", include_str!("../assets/skills/tdd/SKILL.md")),
    ("run-app", include_str!("../assets/skills/run-app/SKILL.md")),
    (
        "record-app",
        include_str!("../assets/skills/record-app/SKILL.md"),
    ),
    (
        "release-note",
        include_str!("../assets/skills/release-note/SKILL.md"),
    ),
];

/// A skill that ships with Moon, without the header of its file.
pub fn skill(name: &str) -> Option<SkillText> {
    let (name, file) = SKILLS.iter().find(|(known, _)| *known == name)?;
    let text = file
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(*file, |(_, text)| text);
    Some(SkillText {
        name: name.to_string(),
        text: text.trim().to_string(),
    })
}

/// The defaults with the person's changes. A change that no longer fits, because a newer Moon
/// renamed or removed what it was about, is left out and logged; the rest still counts.
pub fn with(overrides: &Overrides) -> Setup {
    apply(setup(), overrides)
}

fn apply(mut setup: Setup, overrides: &Overrides) -> Setup {
    for (field, value) in &overrides.0 {
        match changed(&setup, field, value) {
            Ok(changed) => setup = changed,
            Err(error) => log::warn!("Studio setting {field} is not used: {error:#}"),
        }
    }
    setup
}

fn changed(setup: &Setup, field: &str, value: &Value) -> Result<Setup> {
    let mut document = serde_json::to_value(setup)?;
    let mut place = &mut document;
    for name in field
        .strip_prefix('/')
        .context("no leading `/`")?
        .split('/')
    {
        let name = name.replace("~1", "/").replace("~0", "~");
        place = match place {
            Value::Object(fields) => fields.get_mut(&name),
            // Studios are known by `kind`, agents and steps by `name`.
            Value::Array(items) => items.iter_mut().find(|item| {
                ["kind", "name"]
                    .iter()
                    .any(|key| item.get(key).and_then(Value::as_str) == Some(name.as_str()))
            }),
            _ => None,
        }
        .with_context(|| format!("there is no `{name}`"))?;
    }
    *place = value.clone();
    let changed: Setup = serde_json::from_value(document)?;
    for kind in [StudioKind::Research, StudioKind::Release] {
        let finish = |setup: &Setup| {
            let studio = setup.studios.iter().find(|studio| studio.kind == kind);
            studio.map(|studio| studio.when_finished)
        };
        if finish(&changed) != finish(setup) {
            bail!("when {kind:?} stops for the person is locked");
        }
    }
    Ok(changed)
}

/// A model that a CLI on this Mac can run now. The caller lists those of every CLI that is signed
/// in, can be confined for this work and has not reached its limit, in the order of its catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableModel {
    pub choice: ModelChoice,
    /// What the CLI itself would use.
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenModel {
    pub choice: ModelChoice,
    /// One sentence for the person when this is not the first model of the agent
    /// (`FR-SETUP-01.AC3`).
    pub instead_because: Option<String>,
}

/// The order in which Moon prefers its CLIs. The same as `agent_spi::provider_priority`, which
/// this crate cannot use.
const PROVIDERS: &[&str] = &[
    "claude-code",
    "codex",
    "antigravity",
    "opencode",
    "grok",
    "dsh-native",
];

/// Names that model families keep from one version to the next. Within a tier, the family that
/// stands first is taken first.
const FAMILIES: &[(&str, &str, ModelTier)] = &[
    ("claude-", "opus", ModelTier::Strong),
    ("claude-", "fable", ModelTier::Strong),
    ("claude-", "sonnet", ModelTier::Medium),
    ("claude-", "haiku", ModelTier::Light),
    ("gpt-", "astra", ModelTier::Strong),
    ("gpt-", "sol", ModelTier::Medium),
    ("gpt-", "luna", ModelTier::Light),
    ("gemini-", "neon", ModelTier::Medium),
    ("gemini-", "carbon", ModelTier::Light),
];

/// Picks the model for an agent, or for Main Agent (which is `Strong`): the first of `wanted` that
/// is available, else one of the same tier, then of the tier above, then of the tiers below. A
/// model whose family is unknown is taken only when no known one is there, the CLI's own default
/// first. `None` only when `available` is empty.
pub fn choose_model(
    wanted: &[ModelChoice],
    tier: ModelTier,
    available: &[AvailableModel],
) -> Option<ChosenModel> {
    let choice = wanted
        .iter()
        .find(|wanted| available.iter().any(|model| model.choice == **wanted))
        .or_else(|| {
            let best = available
                .iter()
                .min_by_key(|model| preference(tier, model))?;
            Some(&best.choice)
        })?;
    let instead_because = wanted
        .first()
        .filter(|first| *first != choice)
        .map(|first| {
            format!(
                "{} is not available. Uses {}.",
                model_name(&first.model),
                model_name(&choice.model)
            )
        });
    Some(ChosenModel {
        choice: choice.clone(),
        instead_because,
    })
}

/// Smaller is better. `min_by_key` keeps the first of equals, so the CLI's own order decides last.
fn preference(tier: ModelTier, model: &AvailableModel) -> impl Ord + use<> {
    let family = family(&model.choice.model);
    let distance = match (tier, family.map(|(_, tier)| tier)) {
        (_, None) => 3,
        (wanted, Some(found)) if wanted == found => 0,
        (ModelTier::Light, Some(ModelTier::Medium)) => 1,
        (ModelTier::Medium, Some(ModelTier::Strong)) => 1,
        (ModelTier::Strong, Some(ModelTier::Medium)) => 1,
        (_, Some(_)) => 2,
    };
    let provider = PROVIDERS
        .iter()
        .position(|provider| *provider == model.choice.provider)
        .unwrap_or(PROVIDERS.len());
    (
        distance,
        family.is_none() && !model.is_default,
        provider,
        family.map(|(position, _)| position),
        Reverse(version(&model.choice.model)),
    )
}

fn family(model: &str) -> Option<(usize, ModelTier)> {
    FAMILIES
        .iter()
        .enumerate()
        .find(|(_, (prefix, word, _))| {
            model
                .strip_prefix(prefix)
                .is_some_and(|rest| words(rest).any(|found| found == *word))
        })
        .map(|(position, (_, _, tier))| (position, *tier))
}

/// The parts of a model id, without a context size such as `[1m]` or a date such as `20251001`.
fn words(model: &str) -> impl Iterator<Item = &str> {
    let model = model.split_once('[').map_or(model, |(name, _)| name);
    model
        .split('-')
        .filter(|word| word.len() < 8 || !is_number(word))
}

fn is_number(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_digit())
        && word
            .chars()
            .all(|part| part.is_ascii_digit() || part == '.')
}

fn version(model: &str) -> Vec<u32> {
    words(model)
        .filter(|word| is_number(word))
        .flat_map(|word| word.split('.'))
        .filter_map(|number| number.parse().ok())
        .collect()
}

/// "Claude Sonnet 5.6" for `claude-sonnet-5-6`, "GPT-6.2 Sol" for `gpt-6.2-sol`. The model that is
/// missing is in no catalog, so its name has to come from its id.
fn model_name(model: &str) -> String {
    if family(model).is_none() {
        return model.to_string();
    }
    let mut name = String::new();
    let mut after_number = false;
    for word in words(model) {
        let number = is_number(word);
        if !name.is_empty() {
            name.push(match (number, after_number) {
                (true, true) => '.',
                (true, false) if name == "GPT" => '-',
                _ => ' ',
            });
        }
        if word == "gpt" {
            name.push_str("GPT");
        } else {
            let mut letters = word.chars();
            name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
            name.push_str(letters.as_str());
        }
        after_number = number;
    }
    name
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn default_configuration_has_the_shape_of_setup() {
        serde_json::from_str::<Setup>(include_str!("../assets/defaults.json")).unwrap();
    }

    #[test]
    fn fr_setup_04_ac2_a_new_default_reaches_only_what_nobody_edited() {
        let overrides = Overrides([("/agents/QA/role".into(), json!("Mine."))].into());
        let mut newer = setup();
        for agent in &mut newer.agents {
            agent.role = "Newer.".into();
        }
        let setup = apply(newer, &overrides);
        for agent in &setup.agents {
            let expected = if agent.name == "QA" {
                "Mine."
            } else {
                "Newer."
            };
            assert_eq!(agent.role, expected, "{}", agent.name);
        }
    }
}
