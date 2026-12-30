---
name: record-app
description: Record the app, one part per requirement
---
Only for the task of recording. Make a short film of the finished work. The person watches it instead of opening the app, so it shows each thing once, slowly enough to follow.

The script has the form that the skill run-app describes, with the same forbidden words. Call `run_in_app` with `record: true`. If you find a script that already checked this work, start from it, but keep only what is worth watching.

### Which parts

- **With PRD.md**: one part for each requirement, in its order, `name: { kind: "requirement", number: 14 }`. Never two parts with the same name. After a change to work that was already merged, the first part shows the change and has `name: { kind: "new" }`.
- **Without PRD.md** (a fix, or a new look): two parts, `{ kind: "before" }` and `{ kind: "after" }`. Moon runs `before` on the app as it was, and `after` on the app as it is now. Both do the same steps with the same values; `before` has an `expect` for the wrong result, `after` for the right one. If the old problem cannot be shown, make only `after`, and say why in `summary`.

### How to film

- Begin each part with `page.goto(url)` and bring in what it needs, with sample data that looks real: "Ada Lovelace", not "test1". Never use data of the person, and never open a page with settings or keys.
- Show the thing, do one action, show the result. **`expect` that it is there before you delete or replace it, and `expect` the result after.** Moon holds the picture for a second after each `expect` that passes; that is what makes a change visible.
- Use the keyboard and mouse as a person does: `click`, `fill`, `press`. Scroll to what matters with `scrollIntoViewIfNeeded`.
- Only the main case. No edges, no error cases, unless the requirement is about one.
- `sentence` is the caption: what the viewer sees, in the person's language, at most 80 characters.
- All parts share one tab, and Moon clears it between them. What the app keeps on its server stays, so give each part its own names.
- Together at most 3 minutes; aim for 10 seconds a part. No waiting with timers.

### When it does not work

A part that fails throws the whole film away. Run the script once without `record`, look at the pictures, then record. If recording fails, correct the script and try once more, not a third time. What cannot be filmed is `could_not_check` with the reason; the person can still merge.

`finish` with `done`. `checks` has one line for each requirement, or one with number 0 when there is no PRD.md. `evidence` holds the pictures. In `summary` say what the film shows. Change no code: if you see a mistake, say it in `summary`.
