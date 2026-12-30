import { DatabaseSync } from "node:sqlite";

// Letters of any language, because addresses may have them; the length limits are those of SMTP.
const WORD = "[\\p{L}\\p{M}\\p{N}!#$%&'*+/=?^_`{|}~-]+";
const LABEL = "[\\p{L}\\p{N}](?:[\\p{L}\\p{M}\\p{N}-]{0,61}[\\p{L}\\p{M}\\p{N}])?";
const EMAIL = new RegExp(`^(?=.{1,64}@)${WORD}(?:\\.${WORD})*@(?:${LABEL}\\.)+(?=\\p{L})(?!.$)${LABEL}$`, "u");

export function openStore(path = ":memory:") {
  const database = new DatabaseSync(path);
  database.exec("CREATE TABLE IF NOT EXISTS contacts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL UNIQUE)");
  return {
    search(query = "") {
      // Matched and sorted here because SQLite folds the case of ASCII letters only.
      const fold = (text) => text.normalize("NFC").toLowerCase();
      const wanted = fold(query);
      return database
        .prepare("SELECT id, name, email FROM contacts")
        .all()
        .filter((contact) => fold(contact.name).includes(wanted) || fold(contact.email).includes(wanted))
        .sort((left, right) => left.name.localeCompare(right.name, "vi", { sensitivity: "base" }));
    },
    add(name, email) {
      const cleanName = String(name ?? "").trim();
      const cleanEmail = String(email ?? "").trim().toLowerCase();
      if (!cleanName || cleanEmail.length > 254 || !EMAIL.test(cleanEmail)) return { error: "Give a name and a valid email." };
      if (database.prepare("SELECT 1 FROM contacts WHERE email = ?").get(cleanEmail)) {
        return { error: "That email is already saved." };
      }
      database.prepare("INSERT INTO contacts (name, email) VALUES (?, ?)").run(cleanName, cleanEmail);
      return {};
    },
    remove(id) {
      return database.prepare("DELETE FROM contacts WHERE id = ?").run(id).changes > 0;
    },
  };
}
