# Does Main Agent understand a message, and how fast?

30 messages, 15 in English and 15 in Vietnamese, each with the state of a project. `answers.json` was written
before the prompt and is not changed to fit it. The projects and the people are made up.

```sh
python3 run.py --claude "$(command -v claude)" --codex "$(command -v codex)" --out /tmp/routing
python3 grade.py /tmp/routing
```

It needs a signed-in CLI and uses its limit: about 180 short turns. Started again with the same `--out`, it goes on
where it was, so use a new folder after changing the prompt. `grade.py` writes `table.md` and `grade.json`.

- `run.py` opens one CLI process per message, without built-in tools, and answers its calls like Moon would. It
  never reads `answers.json`.
- `grade.py` compares by exact match. `says` is a regular expression, `either` lists Studios that may be there or not.
- `tools.json` holds the output of `studio_core::tools::main_agent_tools()` plus `change_setup`, which has no schema
  there yet. Change it together with `tools.rs`.
- The Studios come from `studio_core/assets/defaults.json`. While that list is empty, pass `--studios FILE`.

Run it before and after every change of `main_agent.md` or of a tool description.
