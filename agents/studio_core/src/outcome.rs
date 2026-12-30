//! The outcome of an agent run (`FR-SES-07`, ADR-28).
//!
//! The main way is the tool server's `finish` tool. The fallback is the last block of the final
//! answer, fenced with three backticks and the word `moon-outcome`, holding exactly the JSON of
//! `finish`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    model::{ArtifactFile, RequirementResult, TaskAssignment},
    store::RequirementDraft,
};

pub const SUMMARY_LIMIT: usize = 120;
pub const FENCE: &str = "moon-outcome";

/// Arguments of the `finish` tool, as the agent sends them. Flat, because not every CLI accepts
/// `oneOf` in a tool schema; `ValidateFinish` turns them into an `Outcome`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishArguments {
    pub result: FinishKind,
    pub summary: String,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// The whole handover file, in a `WriteDocument` step. The agent does not write the file
    /// itself.
    #[serde(default)]
    pub document: Option<String>,
    /// Only in the step that writes `PRD.md`. In `document` the k-th requirement is written
    /// `{R:k}`, counting from 1; Moon puts the real number in when it saves (`FR-HAND-06.AC1`).
    #[serde(default)]
    pub requirements: Vec<crate::store::RequirementDraft>,
    #[serde(default)]
    pub tasks: Vec<crate::model::TaskAssignment>,
    #[serde(default)]
    pub checks: Vec<CheckedRequirement>,
    #[serde(default)]
    pub problems: Vec<Problem>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub options: Vec<crate::model::CardOption>,
    #[serde(default)]
    pub studio: Option<crate::model::StudioKind>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishKind {
    Done,
    NotPassed,
    Question,
    NeedsStudio,
    Cannot,
}

/// A checked outcome, in the form saved in `agent_runs.outcome_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub result: OutcomeResult,
    /// One sentence, at most 120 characters. Moon cuts the rest off and does not treat it as an
    /// error.
    pub summary: String,
    /// Relative to the worktree. Only for comparison: Moon takes the real list of files from git.
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OutcomeResult {
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requirements: Vec<crate::store::RequirementDraft>,
        /// Only in the "Split into tasks" step.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tasks: Vec<crate::model::TaskAssignment>,
        /// Only in a step that checks requirements; exactly one entry for each requirement.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckedRequirement>,
    },
    NotPassed {
        problems: Vec<Problem>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckedRequirement>,
    },
    Question {
        question: String,
        options: Vec<crate::model::CardOption>,
    },
    NeedsStudio {
        studio: crate::model::StudioKind,
        reason: String,
    },
    Cannot {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Where the problem is: a path, a line or the name of a screen.
    pub place: String,
    pub sentence: String,
    /// The `n` of `R<n>`, when the problem belongs to a requirement.
    #[serde(default)]
    pub requirement: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckedRequirement {
    /// `R<n>`; a thread without `PRD.md` uses `0` for the person's own words (`FR-REC-08.AC2`).
    pub requirement: i64,
    pub result: crate::model::RequirementResult,
    pub sentence: String,
    /// Files that `run_in_app` or the agent left in the evidence directory. `validate` refuses a
    /// `Passed` without any (`FR-REC-08.AC1`).
    #[serde(default)]
    pub evidence: Vec<PathBuf>,
    /// What QA saw that the words of the requirement do not decide and that is not worth stopping
    /// for. One sentence, which becomes `ReadyWarning::QaUnsure`. Blank counts as absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsure: Option<String>,
}

/// Why an outcome was handed back to the agent. The `finish` tool returns this sentence as its
/// error, so the agent can fix it in the same turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected(pub String);

/// What `validate` needs to know about the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expect<'a> {
    pub is_check: bool,
    pub writes: Option<crate::model::ArtifactFile>,
    pub splits_tasks: bool,
    pub checks_requirements: &'a [i64],
}

/// The rules:
/// 1. `NotPassed` is valid only with `is_check`, and `problems` is not empty.
/// 2. `Done` in a step that splits work has at least one task, and each task at least one file.
///    `Done` in a step with `writes` has a non-empty `document` of at most 200 KB; for `Prd` there
///    is also at least one requirement, and `document` mentions every `{R:k}` at least once.
/// 3. `checks` has exactly one entry for each number in `checks_requirements`, no more and no
///    fewer.
/// 4. `Done` contains no `Failed` entry.
/// 5. `Question` has 2 to 4 options and at most one `recommended`.
/// 6. A field that does not belong to the kind of outcome is ignored, not an error; for a missing
///    required field, `Rejected` names that field.
/// 7. An entry of `checks` is `Passed`, `Failed` or `CouldNotCheck`. `NotRun` and `LeftOut` are
///    rejected: only the person can take a requirement out of the merge gate (`SBR-14`).
pub trait ValidateFinish {
    fn validate(self, expect: Expect<'_>) -> Result<Outcome, Rejected>;
}

const DOCUMENT_LIMIT: usize = 200 * 1024;

impl ValidateFinish for FinishArguments {
    fn validate(self, expect: Expect<'_>) -> Result<Outcome, Rejected> {
        let summary = self
            .summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if summary.is_empty() {
            return Err(missing("summary", "Say in one sentence what happened."));
        }
        let result = match self.result {
            FinishKind::Done => {
                if let Some(failed) = self
                    .checks
                    .iter()
                    .find(|check| check.result == RequirementResult::Failed)
                {
                    return Err(Rejected(format!(
                        "`result` is `done`, but `checks` says that requirement {} failed. Send \
                         `not_passed` with `problems`, or correct that entry.",
                        failed.requirement
                    )));
                }
                let (document, requirements) = match expect.writes {
                    Some(file) => {
                        let document = checked_document(self.document, file)?;
                        let requirements = if file == ArtifactFile::Prd {
                            check_requirements(&self.requirements, &document)?;
                            self.requirements
                        } else {
                            Vec::new()
                        };
                        (Some(document), requirements)
                    }
                    None => (None, Vec::new()),
                };
                OutcomeResult::Done {
                    document,
                    requirements,
                    tasks: if expect.splits_tasks {
                        check_tasks(&self.tasks)?;
                        self.tasks
                    } else {
                        Vec::new()
                    },
                    checks: checked(self.checks, expect.checks_requirements)?,
                }
            }
            FinishKind::NotPassed => {
                if !expect.is_check {
                    return Err(Rejected(
                        "`not_passed` is only for a step that checks someone else's work. Send \
                         `done` when the work is finished, or `cannot` with a `reason`."
                            .into(),
                    ));
                }
                if self.problems.is_empty() {
                    return Err(missing(
                        "problems",
                        "List what is wrong, each with a `place` and a `sentence`.",
                    ));
                }
                if self.problems.iter().any(|it| is_blank(&it.sentence)) {
                    return Err(missing(
                        "problems[].sentence",
                        "Say what is wrong at each `place`.",
                    ));
                }
                OutcomeResult::NotPassed {
                    problems: self.problems,
                    checks: checked(self.checks, expect.checks_requirements)?,
                }
            }
            FinishKind::Question => {
                let question = required(self.question, "question", "Write the question.")?;
                if !(2..=4).contains(&self.options.len()) {
                    return Err(Rejected(format!(
                        "`options` has {} entries. A question needs 2 to 4 of them.",
                        self.options.len()
                    )));
                }
                if self.options.iter().any(|option| is_blank(&option.label)) {
                    return Err(missing("options[].label", "Name every option."));
                }
                if self.options.iter().filter(|it| it.recommended).count() > 1 {
                    return Err(Rejected(
                        "More than one of `options` is `recommended`. Recommend one at most."
                            .into(),
                    ));
                }
                OutcomeResult::Question {
                    question,
                    options: self.options,
                }
            }
            FinishKind::NeedsStudio => OutcomeResult::NeedsStudio {
                studio: self
                    .studio
                    .ok_or_else(|| missing("studio", "Name the Studio that has to work first."))?,
                reason: required(self.reason, "reason", "Say why that Studio is needed.")?,
            },
            FinishKind::Cannot => OutcomeResult::Cannot {
                reason: required(self.reason, "reason", "Say why it is impossible.")?,
            },
        };
        Ok(Outcome {
            result,
            summary: summary.chars().take(SUMMARY_LIMIT).collect(),
            files: self.files,
        })
    }
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

fn missing(field: &str, what_to_do: &str) -> Rejected {
    Rejected(format!("`{field}` is missing. {what_to_do}"))
}

fn required(value: Option<String>, field: &str, what_to_do: &str) -> Result<String, Rejected> {
    value
        .filter(|value| !is_blank(value))
        .ok_or_else(|| missing(field, what_to_do))
}

fn checked_document(document: Option<String>, file: ArtifactFile) -> Result<String, Rejected> {
    let name = file.file_name();
    let document = required(
        document,
        "document",
        &format!("Send the whole text of {name} in it."),
    )?;
    if document.len() > DOCUMENT_LIMIT {
        return Err(Rejected(format!(
            "`document` is {} KB. {name} may have at most {} KB, so make it shorter.",
            document.len().div_ceil(1024),
            DOCUMENT_LIMIT / 1024
        )));
    }
    Ok(document)
}

fn check_requirements(requirements: &[RequirementDraft], document: &str) -> Result<(), Rejected> {
    if requirements.is_empty() {
        return Err(missing(
            "requirements",
            "PRD.md needs at least one, each with a `sentence` and a `check`.",
        ));
    }
    for (index, requirement) in requirements.iter().enumerate() {
        let number = index + 1;
        for (field, text) in [
            ("sentence", &requirement.sentence),
            ("check", &requirement.check),
        ] {
            if is_blank(text) {
                return Err(Rejected(format!(
                    "`{field}` of entry {number} in `requirements` is missing."
                )));
            }
        }
        let marker = format!("{{R:{number}}}");
        if !document.contains(&marker) {
            return Err(Rejected(format!(
                "`document` never mentions entry {number} of `requirements`. Write {marker} where \
                 its number belongs."
            )));
        }
    }
    Ok(())
}

fn check_tasks(tasks: &[TaskAssignment]) -> Result<(), Rejected> {
    if tasks.is_empty() {
        return Err(missing(
            "tasks",
            "Split the work into at least one task, each with a `title` and `files`.",
        ));
    }
    match tasks
        .iter()
        .position(|task| task.files.is_empty() || is_blank(&task.title))
    {
        Some(index) => Err(Rejected(format!(
            "Entry {} of `tasks` needs a `title` and at least one path in `files`.",
            index + 1
        ))),
        None => Ok(()),
    }
}

/// `expected` is empty in a step that checks no requirements. `checks` does not belong there, so it
/// is dropped like any other field out of place.
fn checked(
    mut checks: Vec<CheckedRequirement>,
    expected: &[i64],
) -> Result<Vec<CheckedRequirement>, Rejected> {
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    for number in expected {
        let entries = checks.iter().filter(|it| it.requirement == *number).count();
        if entries != 1 {
            return Err(Rejected(format!(
                "`checks` has {entries} entries for requirement {number}. It needs exactly one for \
                 each of: {}.",
                listed(expected)
            )));
        }
    }
    for check in &mut checks {
        let number = check.requirement;
        if !expected.contains(&number) {
            return Err(Rejected(format!(
                "`checks` has an entry for requirement {number}, which is not part of this step. \
                 Check only: {}.",
                listed(expected)
            )));
        }
        match check.result {
            RequirementResult::Passed if check.evidence.is_empty() => {
                return Err(Rejected(format!(
                    "Requirement {number} is `passed` without `evidence`. Name the files that show \
                     it, or send `could_not_check`."
                )));
            }
            RequirementResult::Passed
            | RequirementResult::Failed
            | RequirementResult::CouldNotCheck => {}
            RequirementResult::NotRun | RequirementResult::LeftOut => {
                return Err(Rejected(format!(
                    "The `result` of requirement {number} must be `passed`, `failed` or \
                     `could_not_check`. Only the person can leave a requirement out."
                )));
            }
        }
        if is_blank(&check.sentence) {
            return Err(Rejected(format!(
                "`sentence` of requirement {number} in `checks` is missing. Say what you saw."
            )));
        }
        check.unsure = check.unsure.take().filter(|unsure| !is_blank(unsure));
    }
    Ok(checks)
}

fn listed(numbers: &[i64]) -> String {
    numbers
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// How an agent run ended, as the engine sees it (`FR-SES-07.AC3`, `T-ST-05`).
#[derive(Clone, Debug, PartialEq)]
pub enum RunEnd {
    Outcome(Outcome),
    /// The CLI ended normally but without a valid outcome, even after one reminder.
    NoOutcome {
        last_text: String,
    },
    Crashed {
        exit_code: Option<i32>,
        stderr_tail: String,
    },
    Hung,
    RateLimited {
        until: Option<crate::model::Millis>,
    },
    Offline,
    NeedsSignIn,
    /// Stopped by Pause, Delete or Keep for later.
    Stopped,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::model::{ReadyWarning, StudioKind};

    const PLAIN: Expect<'static> = Expect {
        is_check: false,
        writes: None,
        splits_tasks: false,
        checks_requirements: &[],
    };
    const QA: Expect<'static> = Expect {
        is_check: true,
        checks_requirements: &[14, 15],
        ..PLAIN
    };
    const PRD: Expect<'static> = Expect {
        writes: Some(ArtifactFile::Prd),
        ..PLAIN
    };

    fn finish(result: &str, more: Value) -> FinishArguments {
        let mut arguments = json!({ "result": result, "summary": "Fixed the January total." });
        let fields = arguments.as_object_mut().expect("object");
        fields.extend(more.as_object().expect("object").clone());
        serde_json::from_value(arguments).expect("arguments of finish")
    }

    fn accepted(expect: Expect<'_>, result: &str, more: Value) -> OutcomeResult {
        let outcome = finish(result, more).validate(expect).expect("valid");
        let saved = serde_json::to_string(&outcome).expect("json");
        assert_eq!(
            serde_json::from_str::<Outcome>(&saved).expect("saved"),
            outcome
        );
        outcome.result
    }

    /// The agent reads this sentence and nothing else, so it has to contain every one of `says`.
    fn rejected(expect: Expect<'_>, result: &str, more: Value, says: &[&str]) {
        let Rejected(sentence) = finish(result, more.clone())
            .validate(expect)
            .expect_err(&more.to_string());
        for part in says {
            assert!(sentence.contains(part), "{part:?} is not in {sentence:?}");
        }
    }

    fn check(requirement: i64, result: &str) -> Value {
        json!({ "requirement": requirement, "result": result, "sentence": "Seen.", "evidence": ["a.png"] })
    }

    fn option(label: &str, recommended: bool) -> Value {
        json!({ "label": label, "consequence": "", "recommended": recommended })
    }

    // Covers: FR-SES-07.AC4
    #[test]
    fn fr_ses_07_ac1_only_a_checking_step_can_say_not_passed() {
        let problems = json!({ "problems": [{ "place": "a.ts:4", "sentence": "Off by one." }] });
        let review = Expect {
            is_check: true,
            ..PLAIN
        };
        assert!(matches!(
            accepted(review, "not_passed", problems.clone()),
            OutcomeResult::NotPassed { problems, .. } if problems.len() == 1
        ));
        rejected(PLAIN, "not_passed", problems, &["not_passed", "cannot"]);
        rejected(review, "not_passed", json!({}), &["`problems`"]);
        let blank = json!({ "problems": [{ "place": "a.ts:4", "sentence": " " }] });
        rejected(review, "not_passed", blank, &["sentence"]);
    }

    #[test]
    fn a_step_that_splits_work_needs_tasks_with_files() {
        let split = Expect {
            splits_tasks: true,
            ..PLAIN
        };
        let task = |files: Value| json!({ "tasks": [{ "title": "Totals", "files": files }] });
        assert!(matches!(
            accepted(split, "done", task(json!(["a.ts"]))),
            OutcomeResult::Done { tasks, .. } if tasks.len() == 1
        ));
        rejected(split, "done", json!({}), &["`tasks`"]);
        rejected(split, "done", task(json!([])), &["Entry 1", "`files`"]);
    }

    // Covers: FR-HAND-01.AC2
    #[test]
    fn fr_hand_01_ac1_a_handover_file_has_its_smallest_parts() {
        let solution = Expect {
            writes: Some(ArtifactFile::Solution),
            ..PLAIN
        };
        let text = |text: &str| json!({ "document": text });
        assert!(matches!(
            accepted(solution, "done", text("# How\n")),
            OutcomeResult::Done { document: Some(document), .. } if document == "# How\n"
        ));
        rejected(solution, "done", json!({}), &["`document`", "solution.md"]);
        rejected(solution, "done", text(" \n"), &["`document`"]);
        accepted(solution, "done", text(&"a".repeat(DOCUMENT_LIMIT)));
        let long = "a".repeat(DOCUMENT_LIMIT + 1);
        rejected(solution, "done", text(&long), &["201 KB", "200 KB"]);

        let requirement = json!({ "sentence": "Counts January.", "check": "Open Reports." });
        let prd = |document: &str, requirements: Value| json!({ "document": document, "requirements": requirements });
        let two = json!([requirement, requirement]);
        assert!(matches!(
            accepted(PRD, "done", prd("{R:1} and {R:2}", two.clone())),
            OutcomeResult::Done { requirements, .. } if requirements.len() == 2
        ));
        rejected(PRD, "done", prd("Text", json!([])), &["`requirements`"]);
        rejected(PRD, "done", prd("{R:1} {R:20}", two), &["{R:2}"]);
        let unchecked = json!([{ "sentence": "Counts January.", "check": "" }]);
        rejected(
            PRD,
            "done",
            prd("{R:1}", unchecked),
            &["`check`", "entry 1"],
        );
    }

    #[test]
    fn every_requirement_is_checked_exactly_once() {
        let checks = |entries: &[Value]| json!({ "checks": entries });
        let both = checks(&[check(15, "passed"), check(14, "could_not_check")]);
        assert!(matches!(
            accepted(QA, "done", both),
            OutcomeResult::Done { checks, .. } if checks.len() == 2
        ));
        let one = [check(14, "passed")];
        rejected(QA, "done", checks(&one), &["0 entries", "requirement 15"]);
        let twice = [
            check(14, "passed"),
            check(14, "passed"),
            check(15, "passed"),
        ];
        rejected(QA, "done", checks(&twice), &["2 entries", "requirement 14"]);
        let extra = [check(14, "passed"), check(15, "passed"), check(3, "passed")];
        rejected(QA, "done", checks(&extra), &["requirement 3", "14, 15"]);
        let mut sent_back = checks(&one);
        sent_back["problems"] = json!([{ "place": "Reports", "sentence": "Wrong." }]);
        rejected(QA, "not_passed", sent_back, &["requirement 15"]);

        let mut no_picture = check(14, "passed");
        no_picture["evidence"] = json!([]);
        let entries = [no_picture, check(15, "passed")];
        rejected(QA, "done", checks(&entries), &["14", "`evidence`"]);
        let own_words = Expect {
            checks_requirements: &[0],
            ..QA
        };
        accepted(own_words, "done", checks(&[check(0, "passed")]));
    }

    #[test]
    fn done_with_a_failed_requirement_contradicts_itself() {
        let checks = json!({ "checks": [check(14, "passed"), check(15, "failed")] });
        rejected(
            QA,
            "done",
            checks.clone(),
            &["requirement 15", "not_passed"],
        );
        rejected(PLAIN, "done", checks, &["requirement 15"]);
    }

    #[test]
    fn a_question_has_two_to_four_options_and_one_recommendation() {
        let ask = |options: Vec<Value>| json!({ "question": "Which day?", "options": options });
        let some = |count: usize| ask(vec![option("Monday", false); count]);
        for count in [2, 4] {
            accepted(PLAIN, "question", some(count));
        }
        for count in [0, 1, 5] {
            rejected(PLAIN, "question", some(count), &["`options`", "2 to 4"]);
        }
        accepted(
            PLAIN,
            "question",
            ask(vec![option("Monday", true), option("Sunday", false)]),
        );
        let both = ask(vec![option("Monday", true), option("Sunday", true)]);
        rejected(PLAIN, "question", both, &["recommended"]);
        let unnamed = ask(vec![option("", true), option("Sunday", false)]);
        rejected(PLAIN, "question", unnamed, &["label"]);
    }

    // Covers: FR-SES-07.AC3, FR-SES-07.AC5
    #[test]
    fn e_20_a_missing_field_is_named_and_a_field_out_of_place_is_ignored() {
        let options = json!({ "options": [option("A", false), option("B", false)] });
        rejected(PLAIN, "question", options, &["`question`"]);
        rejected(
            PLAIN,
            "needs_studio",
            json!({ "reason": "x" }),
            &["`studio`"],
        );
        rejected(
            PLAIN,
            "needs_studio",
            json!({ "studio": "plan" }),
            &["`reason`"],
        );
        rejected(PLAIN, "cannot", json!({ "reason": " " }), &["`reason`"]);
        rejected(PLAIN, "done", json!({ "summary": " " }), &["`summary`"]);

        let everything = json!({
            "document": "text", "requirements": [{ "sentence": "a", "check": "b" }],
            "tasks": [{ "title": "t", "files": [] }], "checks": [check(9, "passed")],
            "problems": [{ "place": "a", "sentence": "b" }], "question": "q", "options": [option("A", true)],
            "studio": "plan", "reason": "r",
        });
        assert_eq!(
            accepted(PLAIN, "done", everything.clone()),
            OutcomeResult::Done {
                document: None,
                requirements: vec![],
                tasks: vec![],
                checks: vec![],
            }
        );
        assert_eq!(
            accepted(PLAIN, "needs_studio", everything.clone()),
            OutcomeResult::NeedsStudio {
                studio: StudioKind::Plan,
                reason: "r".into(),
            }
        );
        assert_eq!(
            accepted(PLAIN, "cannot", everything),
            OutcomeResult::Cannot { reason: "r".into() }
        );
    }

    #[test]
    fn an_agent_cannot_leave_a_requirement_out() {
        for result in ["not_run", "left_out"] {
            let checks = json!({ "checks": [check(14, result), check(15, "passed")] });
            rejected(QA, "done", checks, &["requirement 14", "Only the person"]);
        }
    }

    #[test]
    fn fr_ses_07_ac2_a_long_summary_is_cut_and_not_refused() {
        let summary = format!("Fixed\n the {}", "tổng ".repeat(60));
        let more = json!({ "summary": summary, "files": ["src/total.ts"] });
        let outcome = finish("done", more).validate(PLAIN).expect("valid");
        assert_eq!(outcome.summary.chars().count(), SUMMARY_LIMIT);
        assert!(outcome.summary.starts_with("Fixed the tổng tổng"));
        assert_eq!(outcome.files, [PathBuf::from("src/total.ts")]);
    }

    #[test]
    fn what_qa_was_not_sure_about_survives_being_saved() {
        let unsure = |unsure: Value| {
            let mut first = check(14, "passed");
            first["unsure"] = unsure;
            let checks = json!({ "checks": [first, check(15, "passed")] });
            match accepted(QA, "done", checks) {
                OutcomeResult::Done { checks, .. } => checks[0].unsure.clone(),
                other => panic!("{other:?}"),
            }
        };
        let sentence = "0x10 became 16 minutes.";
        assert_eq!(unsure(json!(sentence)).as_deref(), Some(sentence));
        assert_eq!(unsure(json!("  ")), None);
        assert_eq!(unsure(Value::Null), None);

        let old = check(14, "passed");
        let read: CheckedRequirement = serde_json::from_value(old).expect("saved before");
        assert_eq!(read.unsure, None);
        let saved = serde_json::to_value(&read).expect("json");
        assert!(saved.get("unsure").is_none());

        let schema = crate::tools::finish_tool().input_schema;
        let checks = "/properties/checks/items/properties";
        let offered = schema.pointer(checks).and_then(Value::as_object);
        assert!(offered.expect("checks").contains_key("unsure"));
    }

    #[test]
    fn the_new_warnings_survive_being_saved() {
        let unsure = ReadyWarning::QaUnsure {
            requirement: 14,
            sentence: "0x10 became 16 minutes.".into(),
        };
        for (warning, kind) in [
            (unsure, "qa_unsure"),
            (ReadyWarning::NoGitIdentity, "no_git_identity"),
        ] {
            let saved = serde_json::to_value(&warning).expect("json");
            assert_eq!(saved["kind"], kind);
            let read = serde_json::from_value::<ReadyWarning>(saved).expect("warning");
            assert_eq!(read, warning);
        }
    }
}
