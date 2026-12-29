import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createLog } from "./log.js";

const log = createLog();
const FILES = {
  "/": ["index.html", "text/html"],
  "/app.js": ["app.js", "text/javascript"],
  "/style.css": ["style.css", "text/css"],
};

function send(response, status, body) {
  response.writeHead(status, { "content-type": "application/json" });
  response.end(body === undefined ? "" : JSON.stringify(body));
}

async function readJson(request) {
  let text = "";
  for await (const chunk of request) text += chunk;
  return JSON.parse(text);
}

createServer(async (request, response) => {
  try {
    const { pathname } = new URL(request.url, "http://localhost");
    if (pathname === "/api/entries" && request.method === "GET") return send(response, 200, log.list());
    if (pathname === "/api/entries" && request.method === "POST") {
      const { project, minutes } = await readJson(request);
      const entry = log.add(project, minutes);
      return entry ? send(response, 201, entry) : send(response, 400, { error: "Give a project and whole minutes." });
    }
    const match = pathname.match(/^\/api\/entries\/(\d+)$/);
    if (match && request.method === "DELETE") return send(response, log.remove(Number(match[1])) ? 204 : 404);
    const file = FILES[pathname];
    if (!file) return send(response, 404, { error: "Not found" });
    response.writeHead(200, { "content-type": file[1] });
    response.end(await readFile(new URL(`./public/${file[0]}`, import.meta.url)));
  } catch (error) {
    send(response, 400, { error: error.message });
  }
}).listen(Number(process.env.PORT) || 3000, "127.0.0.1");
