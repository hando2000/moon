import assert from "node:assert/strict";
import { test } from "node:test";
import { createLog } from "../log.js";

test("only a named project with whole minutes is logged", () => {
  const log = createLog();
  assert.equal(log.add(" Site ", "90").project, "Site");
  assert.equal(log.add("", 10), null);
  assert.equal(log.add("Site", 1.5), null);
  assert.equal(log.list().length, 1);
});

test("deleting removes one entry", () => {
  const log = createLog();
  const first = log.add("Site", 10);
  log.add("Docs", 20);
  assert.equal(log.remove(first.id), true);
  assert.equal(log.remove(first.id), false);
  assert.deepEqual(log.list().map((entry) => entry.project), ["Docs"]);
});
