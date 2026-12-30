---
name: split-tasks
description: Split a plan into small tasks
---
Turn the request into tasks for developers who do not see each other's work.

1. Read the code first. Find where the behavior lives, who else uses it, and which test covers it. For a fix, find the cause, not only the place where it shows.
2. Decide how many tasks there are. **One is the normal answer.** A fix, or a change in one part of the app, is one task. Split only when two pieces can each be finished, tested and understood without the other.
3. Give each task:
   - `title`: what will be true afterwards, in one sentence that a developer can start from. For a fix, name the cause and the function: "Total in `sumMonth` includes the last day of the month".
   - `files`: every file it will change or create, as paths from the root of the repository. Include the test file. Look the paths up; do not guess.

Rules for the split:

- Two tasks never name the same file. When they would, they are one task.
- A test belongs to the task whose code it tests. Never make a task that only writes tests, only cleans up, or only checks.
- When one task needs what another creates, they are one task.
- Put nothing in the list that the person did not ask for. Something else that is wrong goes into `summary`, in a few words.

You write no code and no file. End with `finish`: `result` is `done` and the list is in `tasks`.

Example, for "The total is wrong in January":

```json
{ "result": "done", "summary": "The month filter drops the last day.",
  "tasks": [{ "title": "`sumMonth` counts entries of the last day of the month", "files": ["src/totals.ts", "test/totals.test.ts"] }] }
```
