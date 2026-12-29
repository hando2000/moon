import assert from "node:assert/strict";
import { test } from "node:test";
import { formatAmount, inCategory, parseAmount, total } from "../lib/expenses.js";

test("amounts must be positive numbers", () => {
  assert.equal(parseAmount("12.50"), 12.5);
  assert.equal(parseAmount("0"), null);
  assert.equal(parseAmount("0.004"), null);
  assert.equal(parseAmount("ten"), null);
});

test("totals follow the chosen category", () => {
  const expenses = [
    { category: "Food", amount: 0.1 },
    { category: "Travel", amount: 0.2 },
  ];
  assert.equal(formatAmount(total(expenses)), "$0.30");
  assert.equal(total(inCategory(expenses, "Travel")), 0.2);
  assert.equal(inCategory(expenses, "All").length, 2);
});
