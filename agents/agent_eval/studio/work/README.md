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
