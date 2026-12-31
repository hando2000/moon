use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::json;
use studio_core::{
    config::*,
    defaults::{self, AvailableModel},
    model::{ModelChoice, StudioKind},
    recording::MAX_DURATION_MS,
};

const SKILL_LIMIT: usize = 6 * 1024;

fn skills_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/skills")
}

fn skill(name: &str) -> String {
    let skill = defaults::skill(name).unwrap_or_else(|| panic!("no skill {name}"));
    assert_eq!(skill.name, name);
    skill.text
}

fn studio(setup: &Setup, kind: StudioKind) -> &StudioSetup {
    setup.studios.iter().find(|it| it.kind == kind).unwrap()
}

fn agent_of(step: &StepSetup) -> (&str, &str) {
    match &step.action {
        StepAction::Agents {
            agent, instruction, ..
        }
        | StepAction::Moon {
            agent, instruction, ..
        } => (agent, instruction),
    }
}

/// Fails with the texts that are missing, so that a rewording shows what it lost.
fn mentions(text: &str, wanted: &[&str]) {
    let missing: Vec<_> = wanted.iter().filter(|it| !text.contains(**it)).collect();
    assert!(missing.is_empty(), "missing: {missing:?}");
}

#[test]
fn fr_setup_04_ac1_seven_studios_and_eight_agents_ship_with_moon() {
    use StudioKind::*;
    let setup = defaults::setup();
    let steps: Vec<(StudioKind, Vec<&str>)> = setup
        .studios
        .iter()
        .map(|it| {
            (
                it.kind,
                it.steps.iter().map(|it| it.name.as_str()).collect(),
            )
        })
        .collect();
    let expected: Vec<(StudioKind, Vec<&str>)> = vec![
        (Research, vec!["Compare what exists", "Write the findings"]),
        (Plan, vec!["Write requirements", "Check requirements"]),
        (
            SolutionDesign,
            vec!["Choose the approach", "Check the approach"],
        ),
        (UiUxDesign, vec!["Draw the screens", "Check the screens"]),
        (
            Build,
            vec!["Split into tasks", "Write the code", "Review the code"],
        ),
        (Test, vec!["Run all tests", "Check every requirement"]),
        (
            Release,
            vec![
                "Update from main",
                "Record the feature",
                "Write the release note",
            ],
        ),
    ];
    assert_eq!(steps, expected);

    let agents: Vec<_> = setup.agents.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(
        agents,
        [
            "Researcher",
            "Product Manager",
            "Designer",
            "Reviewer",
            "Architect",
            "Developer",
            "QA",
            "Release Manager"
        ]
    );
    assert_eq!(setup.main_agent.threads_at_once, 3);
    assert!(setup.main_agent.switch_model_at_limit);
    assert_eq!(setup.main_agent.project_rules.len(), 2);
}

#[test]
fn everything_the_configuration_names_exists() {
    let setup = defaults::setup();
    let agents: BTreeSet<_> = setup.agents.iter().map(|it| it.name.as_str()).collect();
    for studio in &setup.studios {
        let kind = studio.kind;
        assert!(
            !studio.purpose.is_empty()
                && !studio.when_to_use.is_empty()
                && !studio.rules.is_empty(),
            "{kind:?}"
        );
        for (position, step) in studio.steps.iter().enumerate() {
            let (agent, instruction) = agent_of(step);
            assert!(agents.contains(agent), "{}: {agent}", step.name);
            assert!(!instruction.is_empty(), "{}", step.name);
            let Some(check) = &step.check else { continue };
            assert_eq!(check.at_most, 2, "{}", step.name);
            match &check.sends_back_to {
                SendBackTo::StudioBefore => assert_eq!(kind, StudioKind::Test),
                SendBackTo::Step { name } => assert!(
                    studio.steps[..position].iter().any(|it| it.name == *name),
                    "{} sends back to {name}",
                    step.name
                ),
            }
        }
    }
    for agent in &setup.agents {
        assert!(!agent.role.is_empty() && !agent.rules.is_empty() && !agent.models.is_empty());
        for name in &agent.skills {
            assert!(defaults::skill(name).is_some(), "{}: {name}", agent.name);
        }
    }
    assert!(defaults::skill("no-such-skill").is_none());
}

#[test]
fn fr_cfg_08_ac2_every_skill_that_ships_has_one_sentence_about_it() {
    let mut found = 0;
    for entry in std::fs::read_dir(skills_directory()).unwrap() {
        let folder = entry.unwrap().path();
        let name = folder.file_name().unwrap().to_str().unwrap();
        let file = std::fs::read_to_string(folder.join("SKILL.md")).unwrap();
        assert!(
            file.len() < SKILL_LIMIT,
            "{name} has {} bytes, the limit is {SKILL_LIMIT}",
            file.len()
        );
        let mut header = file.lines().take(4);
        assert_eq!(header.next(), Some("---"), "{name}");
        assert_eq!(header.next(), Some(format!("name: {name}").as_str()));
        let description = header.next().unwrap().strip_prefix("description: ");
        assert!(description.is_some_and(|it| it.len() > 10), "{name}");
        assert_eq!(header.next(), Some("---"), "{name}");
        let text = skill(name);
        assert!(!text.starts_with("---") && file.trim_end().ends_with(&text));
        found += 1;
    }
    assert_eq!(found, 5);
}

// Covers: FR-SES-03.AC1, FR-SES-03.AC2
#[test]
fn fr_ses_03_ac3_one_developer_works_on_one_list_of_tasks() {
    let setup = defaults::setup();
    let steps = &studio(&setup, StudioKind::Build).steps;
    let work = |position: usize| match &steps[position].action {
        StepAction::Agents { does, copies, .. } => (*does, *copies),
        StepAction::Moon { .. } => panic!("an agent has to do this"),
    };
    assert_eq!(work(0), (AgentWork::SplitTasks, 1));
    assert_eq!(work(1), (AgentWork::WriteCode, 1));
    assert_eq!(work(2), (AgentWork::ReviewOnly, 1));
    mentions(
        &skill("split-tasks"),
        &[
            "One is the normal answer",
            "every file it will change or create",
            "Two tasks never name the same file",
        ],
    );
}

#[test]
fn sbr_09_moon_runs_the_tests_where_no_agent_checks() {
    let setup = defaults::setup();
    for (kind, task) in [
        (StudioKind::Test, MoonTask::RunTests),
        (StudioKind::Release, MoonTask::UpdateFromBase),
    ] {
        let first = &studio(&setup, kind).steps[0];
        assert!(matches!(&first.action, StepAction::Moon { task: found, .. } if *found == task));
        assert!(first.run_project_tests && first.check.is_none());
    }
}

#[test]
fn only_research_and_release_stop_for_the_person() {
    let finish = |setup: &Setup| -> Vec<_> {
        let studios = setup.studios.iter();
        studios
            .filter(|it| it.when_finished != WhenFinished::GoOn)
            .map(|it| (it.kind, it.when_finished))
            .collect()
    };
    let locked = [
        (StudioKind::Research, WhenFinished::AskIfBuilt),
        (StudioKind::Release, WhenFinished::PersonMerges),
    ];
    assert_eq!(finish(&defaults::setup()), locked);
    let release = "/studios/release/when_finished".to_string();
    let changed = defaults::with(&Overrides([(release, json!("go_on"))].into()));
    assert_eq!(finish(&changed), locked);
}

#[test]
fn fr_hand_01_ac1_the_studios_that_owe_a_file_have_a_step_that_writes_it() {
    let setup = defaults::setup();
    let writes = |kind| {
        studio(&setup, kind).steps.iter().any(|step| {
            matches!(&step.action, StepAction::Agents { does, .. } if *does == AgentWork::WriteDocument)
        })
    };
    use StudioKind::*;
    // Build hands over code, and Moon itself writes test-report.md from what QA says.
    let without: Vec<_> = [
        Research,
        Plan,
        SolutionDesign,
        UiUxDesign,
        Build,
        Test,
        Release,
    ]
    .into_iter()
    .filter(|kind| !writes(*kind))
    .collect();
    assert_eq!(without, [Build, Test]);
    mentions(
        &skill("release-note"),
        &[
            "`document`",
            "How to undo it",
            "One sentence for each change",
        ],
    );
}

#[test]
fn fr_rec_02_ac3_a_fix_is_filmed_before_and_after() {
    let text = skill("record-app");
    mentions(
        &text,
        &[
            "one part for each requirement, in its order",
            r#"{ kind: "before" }"#,
            r#"{ kind: "after" }"#,
            r#"{ kind: "new" }"#,
            "make only `after`, and say why",
            "`expect` that it is there before you delete or replace it",
        ],
    );
    let minutes = MAX_DURATION_MS / 60_000;
    mentions(&text, &[&format!("at most {minutes} minutes")]);
}

// Covers: FR-REC-08.AC1, FR-REC-08.AC3, FR-REC-08.AC4
#[test]
fn fr_rec_08_ac2_qa_tries_what_the_person_asked_when_there_is_no_prd() {
    let setup = defaults::setup();
    let check = &studio(&setup, StudioKind::Test).steps[1];
    assert!(matches!(
        &check.action,
        StepAction::Agents { agent, does: AgentWork::UseApp, .. } if agent == "QA"
    ));
    let qa = setup.agents.iter().find(|it| it.name == "QA").unwrap();
    assert!(qa.rules.contains(&"Do not change code".to_string()));
    mentions(
        &skill("run-app"),
        &[
            "Without PRD.md it is 0",
            "Every part needs an `expect`",
            "`expect` that it is there. Then act, then `expect` the result",
            "the app did not start: `could_not_check`",
            "`evidence` holds paths of pictures",
        ],
    );
}

#[test]
fn run_app_says_what_to_do_with_words_that_can_be_read_in_two_ways() {
    mentions(
        &skill("run-app"),
        &[
            "**You can name the words**: `failed`",
            "`finish` with `question`",
            "`passed`, with one sentence in `unsure`",
            "Do not write that a requirement passed or works",
        ],
    );
}

/// The runner refuses a script that uses one of these words, so both lists have to be the same.
#[test]
fn run_app_names_the_forbidden_words() {
    let text = skill("run-app");
    let list = text
        .split_once("```text\n")
        .and_then(|(_, rest)| rest.split_once("\n```"))
        .map(|(list, _)| list)
        .unwrap();
    let forbidden = "import require process globalThis global eval Function constructor prototype \
        __proto__ child_process fetch WebSocket XMLHttpRequest EventSource sendBeacon request \
        newContext context browser newCDPSession exposeFunction exposeBinding setInputFiles \
        addScriptTag storageState route routeFromHAR screenshot pdf Reflect Proxy";
    let words =
        |text: &str| -> BTreeSet<String> { text.split_whitespace().map(str::to_string).collect() };
    assert_eq!(words(list), words(forbidden));
    mentions(
        &text,
        &[
            "Instead of `r.request().method()`",
            "Leave `screenshot` out",
        ],
    );
    for example in text.split("```js\n").skip(1) {
        let example = example.split("\n```").next().unwrap();
        let used: Vec<_> = example
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .filter(|word| words(forbidden).contains(*word))
            .collect();
        assert!(used.is_empty(), "the example uses {used:?}");
    }
}

#[test]
fn a_test_that_needs_a_port_goes_through_moon() {
    for text in [skill("tdd"), defaults::worker_prompt().to_string()] {
        mentions(&text, &["cannot listen on a port", "`run_project_command`"]);
    }
}

#[test]
fn fr_chat_11_ac2_the_worker_prompt_says_which_language() {
    let prompt = defaults::worker_prompt();
    assert!(!prompt.starts_with("You are"), "Moon writes that line");
    mentions(
        prompt,
        &[
            "in the language of the person's latest words",
            "`document` in the language of their first words",
            "Keep labels such as `R12`",
        ],
    );
    mentions(
        defaults::main_agent_prompt(),
        &["reply in the language of the new message"],
    );
}

fn choice(provider: &str, model: &str) -> ModelChoice {
    ModelChoice {
        provider: provider.into(),
        model: model.into(),
    }
}

fn available(provider: &str, models: &[&str]) -> Vec<AvailableModel> {
    models
        .iter()
        .enumerate()
        .map(|(position, model)| AvailableModel {
            choice: choice(provider, model),
            is_default: position == 0,
        })
        .collect()
}

fn claude() -> Vec<AvailableModel> {
    let models = [
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-opus-5-6",
        "claude-sonnet-5-6",
        "claude-haiku-5-5",
    ];
    available("claude-code", &models)
}

fn codex() -> Vec<AvailableModel> {
    let models = ["gpt-6.2-sol", "gpt-6-astra", "gpt-6.3-astra", "gpt-6-luna"];
    available("codex", &models)
}

/// The model of every agent, and Main Agent last.
fn chosen(available: &[AvailableModel]) -> Vec<(String, String)> {
    let setup = defaults::setup();
    let agents = setup
        .agents
        .iter()
        .map(|agent| (agent.name.as_str(), &agent.models, agent.tier));
    agents
        .chain([("Main Agent", &setup.main_agent.models, ModelTier::Strong)])
        .map(|(name, models, tier)| {
            let chosen = defaults::choose_model(models, tier, available).unwrap();
            (name.to_string(), chosen.choice.model)
        })
        .collect()
}

#[test]
fn fr_setup_01_ac1_one_cli_is_enough_for_every_agent() {
    let models = |strong: &str, medium: &str, light: &str| -> Vec<(String, String)> {
        [
            ("Researcher", medium),
            ("Product Manager", strong),
            ("Designer", medium),
            ("Reviewer", strong),
            ("Architect", strong),
            ("Developer", medium),
            ("QA", medium),
            ("Release Manager", light),
            ("Main Agent", strong),
        ]
        .map(|(name, model)| (name.to_string(), model.to_string()))
        .into()
    };
    assert_eq!(
        chosen(&claude()),
        models("claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5")
    );
    assert_eq!(
        chosen(&codex()),
        models("gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna")
    );
}

#[test]
fn fr_setup_01_ac3_the_sentence_names_both_models_and_goes_away() {
    let setup = defaults::setup();
    let choose = |name: &str, available: &[AvailableModel]| {
        let agent = setup.agents.iter().find(|it| it.name == name).unwrap();
        defaults::choose_model(&agent.models, agent.tier, available).unwrap()
    };
    let instead = |name, available: &[AvailableModel]| choose(name, available).instead_because;
    assert_eq!(
        instead("Researcher", &claude()).as_deref(),
        Some("Gemini Neon is not available. Uses Claude Sonnet 5.6.")
    );
    assert_eq!(
        instead("Reviewer", &claude()).as_deref(),
        Some("GPT-6.3 Astra is not available. Uses Claude Opus 5.6.")
    );
    assert_eq!(
        instead("QA", &codex()).as_deref(),
        Some("Claude Sonnet 5.6 is not available. Uses GPT-6.2 Sol.")
    );
    let both = [codex(), claude()].concat();
    assert_eq!(instead("Reviewer", &both), None);
    assert_eq!(choose("Reviewer", &both).choice.model, "gpt-6.3-astra");
}

#[test]
fn fr_cfg_08_ac3_a_model_that_is_gone_is_replaced_by_the_nearest_tier() {
    use ModelTier::*;
    let gone = [choice("codex", "gpt-6.9-gone")];
    let pick = |tier, available: &[AvailableModel]| {
        let chosen = defaults::choose_model(&gone, tier, available)?;
        Some(chosen.choice.model)
    };
    let only = |models: &[&str]| available("claude-code", models);
    let ends = ["claude-haiku-5-5", "claude-opus-5-6"];
    let low = ["claude-haiku-5-5", "claude-sonnet-5-6"];
    assert_eq!(pick(Medium, &only(&ends)).as_deref(), Some(ends[1]));
    assert_eq!(pick(Strong, &only(&low)).as_deref(), Some(low[1]));
    assert_eq!(pick(Medium, &only(&low[..1])).as_deref(), Some(low[0]));
    let high = ["claude-opus-5-6", "claude-sonnet-5-6"];
    assert_eq!(pick(Light, &only(&high)).as_deref(), Some(high[1]));
    // The order of the CLIs counts before the version, and not the order of the list.
    let both = [codex(), claude()].concat();
    assert_eq!(pick(Medium, &both).as_deref(), Some("claude-sonnet-5-6"));
    assert_eq!(pick(Medium, &[]), None);
}

// Covers: FR-CFG-08.AC1
#[test]
fn a_model_of_an_unknown_family_is_the_last_resort() {
    let wanted = [choice("claude-code", "claude-sonnet-5-6")];
    let pick = |available: &[AvailableModel]| {
        defaults::choose_model(&wanted, ModelTier::Medium, available).unwrap()
    };
    let mut grok = available("grok", &["grok-9", "grok-9-mini"]);
    grok.reverse();
    let chosen = pick(&grok);
    assert_eq!(chosen.choice.model, "grok-9");
    assert_eq!(
        chosen.instead_because.as_deref(),
        Some("Claude Sonnet 5.6 is not available. Uses grok-9.")
    );
    grok.retain(|model| !model.is_default);
    assert_eq!(pick(&grok).choice.model, "grok-9-mini");
    grok.extend(available("codex", &["gpt-7-nova", "gpt-6-luna"]));
    assert_eq!(pick(&grok).choice.model, "gpt-6-luna");
}

#[test]
fn a_dated_or_long_context_model_keeps_its_family_and_version() {
    let models = [
        "claude-haiku-4-5-20251001",
        "claude-sonnet-5-5",
        "claude-sonnet-5-6[1m]",
    ];
    let pick = |tier| {
        let wanted = [choice("codex", "gpt-6.2-sol")];
        let chosen = defaults::choose_model(&wanted, tier, &available("claude-code", &models));
        chosen.unwrap().instead_because.unwrap()
    };
    assert!(pick(ModelTier::Medium).ends_with("Uses Claude Sonnet 5.6."));
    assert!(pick(ModelTier::Light).ends_with("Uses Claude Haiku 4.5."));
}

// Covers: FR-SETUP-04.AC2
#[test]
fn a_change_touches_only_its_own_field() {
    let mut expected = defaults::setup();
    expected.main_agent.threads_at_once = 5;
    expected.agents[3].models = vec![choice("claude-code", "claude-opus-5-6")];
    let StepAction::Agents { copies, .. } = &mut expected.studios[4].steps[1].action else {
        panic!("Write the code is done by agents");
    };
    *copies = 3;
    let changes = [
        ("/main_agent/threads_at_once", json!(5)),
        (
            "/agents/Reviewer/models",
            json!([{ "provider": "claude-code", "model": "claude-opus-5-6" }]),
        ),
        (
            "/studios/build/steps/Write the code/action/copies",
            json!(3),
        ),
        // What an older Moon may have saved, and what somebody broke by hand.
        ("/agents/Nobody/role", json!("x")),
        ("/agents/QA/colour", json!("red")),
        ("/agents/QA/rules", json!("not a list")),
        ("main_agent", json!(null)),
    ];
    let overrides = Overrides(changes.map(|(field, value)| (field.into(), value)).into());
    assert_eq!(defaults::with(&overrides), expected);
    assert_eq!(defaults::with(&Overrides::default()), defaults::setup());
}
