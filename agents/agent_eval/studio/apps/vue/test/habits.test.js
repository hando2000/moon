import assert from "node:assert/strict";
import { test } from "node:test";
import { createHabit, progress, toggleHabit } from "../src/habits.js";

test("a habit needs a new, non-blank name", () => {
  const walk = createHabit([], " Walk ");
  assert.equal(walk.name, "Walk");
  assert.equal(createHabit([walk], "walk"), null);
  assert.equal(createHabit([], "  "), null);
});

test("toggling moves the streak and the progress", () => {
  const walk = createHabit([], "Walk");
  const done = toggleHabit(walk);
  assert.equal(done.streak, 1);
  assert.equal(toggleHabit(done).streak, 0);
  assert.equal(progress([done, walk]), 50);
});
