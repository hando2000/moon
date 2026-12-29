import assert from "node:assert/strict";
import { test } from "node:test";
import { openStore } from "../store.js";

test("a contact needs a name and a new, valid email", () => {
  const store = openStore();
  assert.deepEqual(store.add("Ada", "ADA@example.com"), {});
  assert.ok(store.add("Other", "ada@example.com").error);
  assert.ok(store.add("Bob", "bob").error);
});

test("contacts are sorted, searchable and removable", () => {
  const store = openStore();
  store.add("zed", "zed@example.com");
  store.add("Ada", "ada@example.com");
  assert.deepEqual(store.search().map((contact) => contact.name), ["Ada", "zed"]);
  assert.equal(store.search("ZE").length, 1);
  assert.equal(store.remove(store.search("ada")[0].id), true);
  assert.equal(store.search().length, 1);
});

test("case and order hold for names outside ASCII", () => {
  const store = openStore();
  store.add("Zed", "zed@example.com");
  store.add("Ánh", "anh@example.com");
  assert.deepEqual(store.search().map((contact) => contact.name), ["Ánh", "Zed"]);
  assert.equal(store.search("ánh").length, 1);
});
