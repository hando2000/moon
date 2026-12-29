import express from "express";
import { fileURLToPath } from "node:url";
import { openStore } from "./store.js";

const store = openStore(process.env.DATABASE);
const app = express();
app.use(express.json());
app.use(express.static(fileURLToPath(new URL("./public", import.meta.url))));

app.get("/api/contacts", (request, response) => response.json(store.search(String(request.query.q ?? ""))));

app.post("/api/contacts", (request, response) => {
  const result = store.add(request.body?.name, request.body?.email);
  response.status(result.error ? 400 : 201).json(result);
});

app.delete("/api/contacts/:id", (request, response) => {
  response.sendStatus(store.remove(Number(request.params.id)) ? 204 : 404);
});

app.listen(Number(process.env.PORT) || 3000, "127.0.0.1");
