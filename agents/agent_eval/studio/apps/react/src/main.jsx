import { useState } from "react";
import { createRoot } from "react-dom/client";
import { addBook, summary, toggleBook, visibleBooks } from "./books.js";
import "./styles.css";

const FILTERS = [
  ["all", "All"],
  ["unread", "Unread"],
  ["finished", "Finished"],
];

function App() {
  const [books, setBooks] = useState([]);
  const [title, setTitle] = useState("");
  const [author, setAuthor] = useState("");
  const [filter, setFilter] = useState("all");
  const shown = visibleBooks(books, filter);

  function submit(event) {
    event.preventDefault();
    setBooks(addBook(books, title, author));
    setTitle("");
    setAuthor("");
  }

  return (
    <main>
      <h1>Reading list</h1>
      <form onSubmit={submit}>
        <input aria-label="Title" placeholder="Title" value={title} onChange={(event) => setTitle(event.target.value)} />
        <input aria-label="Author" placeholder="Author" value={author} onChange={(event) => setAuthor(event.target.value)} />
        <button type="submit">Add book</button>
      </form>
      <nav>
        {FILTERS.map(([value, label]) => (
          <button key={value} className={filter === value ? "selected" : ""} onClick={() => setFilter(value)}>
            {label}
          </button>
        ))}
      </nav>
      <p data-testid="summary">{summary(books)}</p>
      {books.length === 0 ? (
        <p className="empty">No books yet. Add your first one above.</p>
      ) : shown.length === 0 ? (
        <p className="empty">No {filter} books.</p>
      ) : (
        <ul>
          {shown.map((book) => (
            <li key={book.id} className={book.finished ? "finished" : ""}>
              <label>
                <input type="checkbox" checked={book.finished} onChange={() => setBooks(toggleBook(books, book.id))} />
                <span className="title">{book.title}</span>
                <span className="author">{book.author}</span>
              </label>
            </li>
          ))}
        </ul>
      )}
    </main>
  );
}

createRoot(document.getElementById("root")).render(<App />);
