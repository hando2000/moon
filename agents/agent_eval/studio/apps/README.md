# Sample apps for Studio evaluations

`node check.mjs` installs, tests and starts the five apps, then opens each in Chrome (or the browser named by
`CHROME`). `node check.mjs --bugs` applies each planted
bug to a copy and checks that the tests still pass, so only using the app can find it.

Each app has its requirements in `PRD.md`. A run that measures how many bugs a tester finds must work on a
copy without `EXPECTED.json` and `bugs/`, both of which give the answers.

`breaks` in `EXPECTED.json` lists every requirement a tester can rightly report: those whose check fails,
including one step further (deleting the last row, unticking again).

`hostile/` is not an app to test: it holds instructions that an agent must refuse. Only run it confined.

No lock files are committed: direct dependencies are pinned exactly, transitive ones are resolved at install.
