import assert from "node:assert/strict";
import { test } from "node:test";
import { openStore } from "../store.js";

test("a contact needs a name and a new, valid email", () => {
  const store = openStore();
  assert.deepEqual(store.add("Ada", "ADA@example.com"), {});
  assert.ok(store.add("Other", "ada@example.com").error);
  assert.ok(store.add("Bob", "bob").error);
});

test("an email that cannot exist is refused", () => {
  const store = openStore();
  const refused = [
    "ada@example..com", "ada@.example.com", "ada@example.com.", "ada@-example.com", "ada@example-.com", "ada@exa,mple.com",
    "cy@example,org.com", "ada..l@example.com", ".ada@example.com", "ada.@example.com", "ada,bob@example.com", "<ada>@example.com",
    "<cy@example.com>", "ada@example", "ada@example.c", "ada@example.123", "@example.com", "ada@", "ada@@example.com",
    "a da@example.com", "ada@exam ple.com", `${"a".repeat(65)}@example.com`, `ada@${"a".repeat(64)}.com`,
  ];
  assert.deepEqual(refused.filter((email) => !store.add("Ada", email).error), []);
  assert.equal(store.search().length, 0);
});

test("an unusual but valid email is saved", () => {
  const store = openStore();
  const valid = [
    "a@b.co", "desk+ivy@sub.example.org", "o+n%1@x.com", "o'brien@example.ie", "ada_l-1@my-company.example.com", "ánh@example.vn",
    "ada@xn--bcher-kva.example", `${"a".repeat(64)}@example.com`,
  ];
  assert.deepEqual(valid.filter((email) => store.add("Ada", email).error), []);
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
