---
name: run-app
description: Start the app and use it like a person
---
You write a browser script in your scratch folder, for example `check.mjs`, and call `run_in_app` with its path. Moon starts the app with data of its own, runs the script in a real browser, takes pictures and closes the app. Your own commands cannot start or reach it.

```js
export const parts = [
  {
    name: { kind: "requirement", number: 2 },
    sentence: "Archiving a note takes it off the list",
    async run({ page, url, expect }) {
      await page.goto(url);
      await page.getByLabel("Note").fill("Milk");
      await page.getByRole("button", { name: "Add" }).click();
      await expect(page.getByRole("listitem")).toHaveText(["Milk"]);
      await page.getByRole("button", { name: "Archive" }).click();
      await expect(page.getByRole("listitem")).toHaveCount(0);
    },
  },
];
```

- `number` is the number in `R<n>`. Without PRD.md it is 0: the requirement is what the person asked, so do their steps and see that the problem is gone.
- Every part needs an `expect`. A part stops at its first `expect` that fails and the next part still runs, so give each case its own part. Several parts may have the same number.
- Each part begins with a new browser page. What the app keeps on its server stays until `run_in_app` ends. Put parts that need an empty app first.
- **Before you delete or replace something, `expect` that it is there. Then act, then `expect` the result.** Otherwise nobody can see that it was ever there.
- Write what the requirement promises into `expect`, not what the app did. Read the code only to find labels.
- Assert exact texts and whole lists: every row, its order, and what must not be there.
- A locator that matches two elements fails. Pick one with its text or `exact: true`: `getByRole("alert")` can also match an element of the framework.
- If a tick can take the row off the list, as under a filter, use `click()`, not `check()` or `uncheck()`: those wait for a tick on a row that is gone.
- Choose data that proves one thing at a time. To show that a search looks at emails, search for a part of the email that is not in the name.

A script has only `page` and `expect` of Playwright, and `url`. It is not run if one of these words stands outside of a text or comment, also as a property, or if a property is read as `page["name"]`:

```text
import require process globalThis global eval Function constructor prototype __proto__ child_process
fetch WebSocket XMLHttpRequest EventSource sendBeacon request newContext context browser newCDPSession
exposeFunction exposeBinding setInputFiles addScriptTag storageState route routeFromHAR screenshot pdf
Reflect Proxy
```

Instead of `r.request().method()` or waiting for an answer of the server, `expect` what the page shows afterwards. Leave `screenshot` out: Moon takes the pictures. Instead of a second `context`, use another part.

### What to try

Do the Check exactly as written; it is one example. Then try the rest of the sentence:

- every word of it: each kind of thing it names, each input it accepts or refuses, each place where something should follow
- other values: the smallest, a large one, one at a limit and one just past it, a fraction, upper and lower case, spaces around it
- several items, and acting on the first, the middle and the last
- doing it, undoing it, doing it again
- requirements together: act while a filter or search is on, then look at the whole page
- does a message, highlight or empty text go away when it no longer applies, and come back when it does

### Look at the pictures

Open every picture or sheet that `run_in_app` returns, also when all parts passed. An `expect` on text does not see colors, sizes, or what is highlighted, struck through or cut off. When the requirement says how something looks, compare. If unsure, open the larger picture or use `toHaveCSS`.

### What to report

First be sure it is the app and not your script: read the error, look at the picture, see it in a second run. A script that found no button, or rows of another part, says nothing about the app.

For each requirement, ask which of its words the app breaks:

- **You can name the words**: `failed`. Also when the words set a condition ("valid", "unused") and the app takes a value that clearly breaks it, though no example has that value. Give the words and the value you typed.
- **No words decide it, it happens in normal use, and people could want either**: `finish` with `question`. Quote the words, say what the app does, one option for each reading. At most one question, with everything in it. If something else failed, report that first with `not_passed` and mark this `could_not_check`.
- **No words decide it, and only unusual input shows it** (`0x10` for "whole minutes"): `passed`, with one sentence in `unsure`: what you did, what the app did, which words do not decide it. If torn between this and a question, take this.
- **Clear and arguable values both got through**: `failed` with the clear one; the arguable one goes in `unsure`.
- **You could not find out**, or the app did not start: `could_not_check`, and why. Never `passed`.
- Something you would do differently, but no words are about it: no failure.

If one problem breaks two requirements, report both.

`finish` with `done` when nothing failed, else `not_passed` with one entry in `problems` each. `checks` has exactly one line for each requirement: `sentence` says what you did, what the page showed and should have shown; `evidence` holds paths of pictures. In `summary` say what you tried and what you saw. Do not write that a requirement passed or works.
