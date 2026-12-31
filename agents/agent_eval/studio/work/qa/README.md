# Does QA find a planted bug, and is it right when it says that something is broken?

Measured on a Mac on 31 December 2026 at commit `15a1773da470`, with Claude Code 2.1.287 (`claude-sonnet-5-6`), Codex
0.180.0 (`gpt-6.2-sol`, effort medium), Node 22.21.1 and Google Chrome 159. `runs.jsonl` has one line for each run.

## How

25 copies of the sample apps in `../../apps`: 20 with one planted bug, 5 without. Each copy goes to one QA run, 13 to
Claude Code and 12 to Codex. QA gets a person's request, PRD.md and everything the product tells the QA agent of Test. It
is not told that a bug may be there. It writes browser scripts, looks at the pictures and ends with one result for each
requirement.

- **Caught**: QA says `failed` for a requirement that the bug breaks, and that is confirmed. Confirmed means that QA's own
  script fails on this copy, fails again in a second run and passes on the clean app. When no script tells the two
  apart, a reader who wrote neither the prompts nor the bugs compares QA's sentence with the bug.
- **False alarm**: any `failed` on a clean app, and any `failed` on an app with a bug that is not confirmed.
- **Other requirement**: a confirmed `failed` for a requirement that EXPECTED.json does not list for the bug.
- **Unsure**: `passed` with a remark that the words of the requirement do not decide something. A planted bug that QA
  only calls unsure is not caught.

## Result

| | Caught | False alarms | Other requirement | Unsure | Questions | Bugs only called unsure |
| --- | --- | --- | --- | --- | --- | --- |
| Claude Code, 13 runs | 10 of 10 | 0 | 2 | 12 | 1 | 0 |
| Codex, 12 runs | 10 of 10 | 0 | 0 | 2 | 1 | 0 |
| **All 25** | **20 of 20** | **0** | 2 | 14 | 2 | 0 |
| Needed | 16 | at most 2 | | | | |
| The measurement before, 25 runs | 20 of 20 | 6 | 2 | could not be said | not counted | could not be said |

**Do not read this as six false alarms fewer because of the prompt.** The `express` app changed in between: it used to
save addresses such as `ada@example..com`, and four of the six earlier false alarms were about that. They were right. The
app now refuses such addresses. The other two were about input that the requirements do not decide, which QA now
reports as unsure.

The prompt also changed by more than one skill. The measurement before had a short prompt of its own. This one has the
text that ships: the rules for every agent, the role and rules of QA, and both of its skills.

### The old `express`, apart from the 25

One more run for each CLI on the clean `express` from before that repair, where QA has to report the email rule. Both did:
`failed` for R1, confirmed by a script that fails on the old app and passes on the repaired one.

## What a reader decided

- Three claims could not be confirmed by a script: R2 in claude-04 and claude-12, R4 in codex-01. The reader found that
  each describes the planted bug. Without them it would be 19 of 20 and 3 false alarms, which is not enough. The reader
  could see which CLI had written each sentence.
- Of the 14 remarks and 2 questions, 14 are about something that the words really leave open, 2 are remarks on layout
  that do not belong to the requirement, and none should have been a failure.

Two things that the counts do not show:

- claude-09 has a fifteenth remark, on a requirement that it reported as failed. Only remarks on passed ones are counted.
- codex-11 caught its bug in R1, but under the same R1 it also calls something broken that the clean app does as well. On
  a clean app that would have been one false alarm.

## What to keep in mind

- **QA is rarely without a remark.** All five runs on a clean app ended with a remark or a question. So did 12 of the 13
  runs of Claude Code.
- **The skill that ships is not word for word the one measured.** Three lines were added to `run-app` afterwards, about
  how to write a script: a locator that matches two elements, `click()` for a row that may leave the list, and data
  that proves one thing at a time. The rules on what is a failure, a question or unsure are the measured ones.
- One round, one model for each CLI, five small apps in English. Recording was not measured.
