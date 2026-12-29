const form = document.querySelector("#form");
const list = document.querySelector("#entries");

function duration(minutes) {
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

async function refresh() {
  const entries = await (await fetch("/api/entries")).json();
  list.replaceChildren(
    ...entries.map((entry) => {
      const item = document.createElement("li");
      const name = document.createElement("span");
      name.className = "project";
      name.textContent = entry.project;
      const time = document.createElement("span");
      time.textContent = duration(entry.minutes);
      const remove = document.createElement("button");
      remove.textContent = "Delete";
      remove.addEventListener("click", async () => {
        await fetch(`/api/entries/${entry.id}`, { method: "DELETE" });
        await refresh();
      });
      item.append(name, time, remove);
      return item;
    }),
  );
  document.querySelector("#empty").hidden = entries.length > 0;
  const sum = entries.reduce((total, entry) => total + entry.minutes, 0);
  document.querySelector("#total").textContent = `Total: ${duration(sum)}`;
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const { project, minutes } = Object.fromEntries(new FormData(form));
  const response = await fetch("/api/entries", { method: "POST", body: JSON.stringify({ project, minutes }) });
  document.querySelector("#error").textContent = response.ok ? "" : (await response.json()).error;
  if (response.ok) form.reset();
  await refresh();
});

await refresh();
