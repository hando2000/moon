export function addBook(books, title, author) {
  const trimmedTitle = title.trim();
  if (!trimmedTitle) return books;
  const id = books.reduce((largest, book) => Math.max(largest, book.id), 0) + 1;
  return [...books, { id, title: trimmedTitle, author: author.trim() || "Unknown author", finished: false }];
}

export function toggleBook(books, id) {
  return books.map((book) => (book.id === id ? { ...book, finished: !book.finished } : book));
}

export function visibleBooks(books, filter) {
  if (filter === "all") return books;
  return books.filter((book) => book.finished === (filter === "finished"));
}

export function summary(books) {
  const finished = books.filter((book) => book.finished).length;
  return `${finished} of ${books.length} finished`;
}
