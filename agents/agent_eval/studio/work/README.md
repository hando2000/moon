# Can the default agents repair a bug?

Five bugs that were planted in the sample apps next door, each told in the words of a person who ran into it. The default
agents of Build split the work, repair the bug and review it. QA of Test then uses the app. Every agent runs in the CLI
and with the model that `agents/studio_core/assets/defaults.json` names, so one round needs both Claude Code and Codex.

- `cases.json`: which bug, and what the person says. Nothing in it says where the bug is.
- `probes/<id>.mjs`: does what the person did, and fails for as long as the bug is there. A script for `run_in_app`.
- `run.py --report`: grades `results.json`. What counts is at the top of that file. At least 4 of 5 are needed.

`npm test` passes with every planted bug, so it only shows that a repair broke nothing.

There is no command here yet that starts the agents: that is the work of the Studio engine. Until it can, a script outside
of this repository plays the engine with the same prompts, tools and sandbox, and writes `results.json`. Run it again
after a change to the prompts, the skills or the default models.

## Result

Measured on a Mac on 31 December 2026 at commit `15a1773da470`, with Claude Code 2.1.287 and Codex 0.180.0: **5 of 5**. The
Architect was `claude-opus-5-6`, the Developer `gpt-6.2-sol`, the Reviewer `gpt-6.3-astra` and QA `claude-sonnet-5-6`. One
round, so this shows that it can work, not how often it does.

- In every case the first repair was right and the Reviewer sent nothing back.
- The Reviewer got the changes in its prompt. On Codex it could also run commands, which it did; in the product it can
  only read.
- What QA says first is graded. Nothing goes back to Build after Test, as it would in the product.
- Three lines were added to the skill `run-app` afterwards. `qa/README.md` says which.

`qa/` holds another measurement: how many planted bugs QA finds, and how often it is wrong.
