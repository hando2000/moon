# Does Main Agent understand a message, and how fast?

30 messages, 15 in English and 15 in Vietnamese, each with the state of a project. `answers.json` was written
before the prompt and is not changed to fit it. The projects and the people are made up.

```sh
python3 run.py --claude "$(command -v claude)" --codex "$(command -v codex)" --out /tmp/routing
python3 grade.py /tmp/routing
```

`python3 run.py --report` takes the messages through Moon's own code instead (`studio_engine::main_agent`, over the
real adapters), grades them, and ends with 1 below the thresholds: 27 of 30 right about the intent, 26 of 30 about
the route, no question taken for work, and a first call within 12 seconds for nine in ten. It builds the tests of
`studio_engine` first and sends 120 turns. It stops at once when a model uses something that is not one of its tools.

Both need a signed-in CLI and use its limit; the first is about 180 short turns. Started again with the same `--out`,
they go on where they were, so use a new folder after changing the prompt. `grade.py` writes `table.md` and `grade.json`.

- `run.py` opens one CLI process per message, without built-in tools, and answers its calls like Moon would. It
  never reads `answers.json`.
- `grade.py` compares by exact match. `says` is a regular expression that the reply or the words of a call must match
  and `never` one that they must not; `either` lists Studios that may be there or not. A name of a thread does not
  count as words, and words that are not in the message are wrong. The answers are limited to the tools and the Studios
  a run had: without `change_setup` the right answer is to say that it cannot be done.
- `tools.json` holds the output of `studio_core::tools::main_agent_tools()` plus `change_setup`, which has no schema
  there yet. Change it together with `tools.rs`.
- The Studios come from `studio_core/assets/defaults.json`. While that list is empty, pass `--studios FILE`.

Run it before and after every change of `main_agent.md` or of a tool description.
