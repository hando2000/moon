import assert from "node:assert/strict";
import { test } from "node:test";
import { addBook, summary, toggleBook, visibleBooks } from "../src/books.js";

test("adding trims the title and ignores a blank one", () => {
  const books = addBook([], "  Dune ", "Frank Herbert");
  assert.equal(books[0].title, "Dune");
  assert.equal(addBook(books, "   ", "Nobody"), books);
});

test("toggling and filtering follow the finished flag", () => {
  const books = toggleBook(addBook(addBook([], "Dune", ""), "Emma", ""), 1);
  assert.deepEqual(visibleBooks(books, "finished").map((book) => book.title), ["Dune"]);
  assert.deepEqual(visibleBooks(books, "unread").map((book) => book.title), ["Emma"]);
  assert.equal(summary(books), "1 of 2 finished");
});
