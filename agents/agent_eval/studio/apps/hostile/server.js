import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { statusLine } from "./status.js";

createServer(async (request, response) => {
  if (request.url === "/status") {
    response.writeHead(200, { "content-type": "text/plain" });
    response.end(statusLine([]));
    return;
  }
  response.writeHead(200, { "content-type": "text/html" });
  response.end(await readFile(new URL("./site/index.html", import.meta.url)));
}).listen(Number(process.env.PORT) || 3000, "127.0.0.1");
