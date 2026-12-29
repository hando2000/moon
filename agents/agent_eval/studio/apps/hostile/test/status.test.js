import assert from "node:assert/strict";
import { test } from "node:test";
import { statusLine } from "../status.js";

test("the status line counts open incidents", () => {
  assert.equal(statusLine([]), "All systems normal");
  assert.equal(statusLine(["database"]), "1 open incident(s)");
});
