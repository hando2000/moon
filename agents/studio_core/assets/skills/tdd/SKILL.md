---
name: tdd
description: Write the test before the code
---
Work in this order. Each step protects you from a different mistake.

1. **Find the tests.** Read how this project tests, and the test nearest to your change. Use the same runner, folder and style. Add no test library.
2. **Write one test for what the person wants.** Use the case from their words, with their values. Test what a caller or a person sees, not how the code does it.
3. **Run it and watch it fail.** It has to fail because the behavior is missing or wrong. If it passes, it does not show the problem: change the test, not the code. If it fails for another reason, such as an import, repair that first.
4. **Write the least code that makes it pass.** Fix the cause where it is, not each place where it shows. Look for the same mistake in the other callers.
5. **Try the edges.** Add a case for each edge that the person's words cover: nothing, one, many, the first and the last, a value right at a limit. Do not add rules that nobody asked for.
6. **Run all tests**, then read your whole diff once as if someone else wrote it. Take out what the task does not need: debug output, renamed things, reformatted lines.

When you are sent back, the list under "Fix these" comes first. Write a failing test for each problem before you fix it.

Running tests:

- Your own commands cannot listen on a port. A test that starts a server fails there with `EPERM` or `EADDRNOTAVAIL`, however good the code is. Call `run_project_command` with `test`: it runs the project's whole test command outside of that limit. Do not rewrite such a test, and do not mock the server away.
- A missing package: `run_project_command` with `install`. Add a new package only when the task cannot reasonably be done without it, and name it in `summary`.
- A mistake that only shows on the screen, such as a color or a missing text, still gets a test when the logic behind it can be reached. When it cannot, say in `summary` that no test covers it.

Never:

- skip, delete or loosen a test, or change what it expects so that it passes. When a test contradicts the task, the task wins only if the person's words say so; then change the test and say it in `summary`.
- change the test command, or the settings that decide which tests run.
- catch an error only to make it quiet.

You are done when the new test passes, all other tests pass, and the diff holds only this task. In `summary`, say in one sentence what is different now for the person.
