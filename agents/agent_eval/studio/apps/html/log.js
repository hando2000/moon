export function createLog() {
  let entries = [];
  let nextId = 1;
  return {
    list: () => entries,
    add(project, minutes) {
      const name = String(project ?? "").trim();
      const count = Number(minutes);
      if (!name || !Number.isInteger(count) || count <= 0) return null;
      const entry = { id: nextId++, project: name, minutes: count };
      entries = [...entries, entry];
      return entry;
    },
    remove(id) {
      const before = entries.length;
      entries = entries.filter((entry) => entry.id !== id);
      return entries.length < before;
    },
  };
}
