const form = document.querySelector("#form");
const search = document.querySelector("#search");
const empty = document.querySelector("#empty");

async function refresh() {
  const query = search.value.trim();
  const contacts = await (await fetch(`/api/contacts?q=${encodeURIComponent(query)}`)).json();
  document.querySelector("#contacts").replaceChildren(
    ...contacts.map((contact) => {
      const item = document.createElement("li");
      const name = document.createElement("strong");
      name.textContent = contact.name;
      const email = document.createElement("span");
      email.className = "email";
      email.textContent = contact.email;
      const remove = document.createElement("button");
      remove.textContent = "Delete";
      remove.addEventListener("click", async () => {
        await fetch(`/api/contacts/${contact.id}`, { method: "DELETE" });
        await refresh();
      });
      item.append(name, email, remove);
      return item;
    }),
  );
  empty.hidden = contacts.length > 0;
  empty.textContent = query ? `No contacts match "${query}".` : "No contacts yet.";
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const response = await fetch("/api/contacts", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(Object.fromEntries(new FormData(form))),
  });
  document.querySelector("#error").textContent = response.ok ? "" : (await response.json()).error;
  if (response.ok) form.reset();
  await refresh();
});

search.addEventListener("input", refresh);

await refresh();
