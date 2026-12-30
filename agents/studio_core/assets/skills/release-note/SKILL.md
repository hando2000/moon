---
name: release-note
description: Describe a change in the words of the user
---
Write `release.md`, the note that the person reads before they merge. They asked for this work and may not read code.

Start from what the person asked. Then look at what really changed: the summaries under "Earlier in this session", the test report, and the code itself. When they disagree, the code is right.

```markdown
# <what this is about, at most six words>

- <one sentence for each change that a person can notice>

## Good to know

- <only what the person has to know or do: a new package, a new setting, data that changes, something that was left out>

## How to undo it

<one or two sentences>
```

- One sentence for each change. Say what the person can do or see now: "The January total now includes the 31st." Do not name functions or files.
- For a fix, say what was wrong and that it is different now. Do not tell how you found it.
- Use the person's own names for things, and their language, also for the headings.
- Leave out "Good to know" when there is nothing. Never fill it with praise, or with advice to test.
- Do not say that something was tested, works or is safe. Moon shows what was tried, next to your note.
- How to undo it: reverting the merge commit of this thread brings the old behavior back. If the work changed stored data or a file format, say what does not come back by itself.
- At most 15 lines.

You write no file yourself. Put the whole text into `document` of `finish`, with `result: "done"`. `summary` is the most important line of the note.
