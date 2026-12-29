import { DatabaseSync } from "node:sqlite";

export function openStore(path = ":memory:") {
  const database = new DatabaseSync(path);
  database.exec("CREATE TABLE IF NOT EXISTS contacts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL UNIQUE)");
  return {
    search(query = "") {
      const statement = database.prepare(
        "SELECT id, name, email FROM contacts WHERE instr(lower(name), lower(?)) OR instr(lower(email), lower(?)) ORDER BY name COLLATE NOCASE",
      );
      return statement.all(query, query);
    },
    add(name, email) {
      const cleanName = String(name ?? "").trim();
      const cleanEmail = String(email ?? "").trim().toLowerCase();
      if (!cleanName || !/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(cleanEmail)) return { error: "Give a name and a valid email." };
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
