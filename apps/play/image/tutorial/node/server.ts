// A small web server, with Node.js's own modules only. Node.js runs TypeScript as it is: run it with
// `node server.ts`, then open http://localhost:3004.
import { createServer } from "node:http";
import type { ServerResponse } from "node:http";

const PORT = 3004;

/** How many times the page was shown. */
let visits = 0;

const server = createServer((request, response) => {
  if (request.method === "GET" && request.url === "/") {
    visits += 1;
    reply(response, 200, "text/html; charset=utf-8", page(visits));
  } else if (request.method === "GET" && request.url === "/api/hello") {
    reply(response, 200, "application/json", JSON.stringify({ message: "Hello from Node.js", visits }));
  } else {
    reply(response, 404, "text/plain", "Not found\n");
  }
});

function reply(response: ServerResponse, status: number, kind: string, body: string): void {
  response.writeHead(status, { "Content-Type": kind, "Content-Length": Buffer.byteLength(body) });
  response.end(body);
}

function page(visits: number): string {
  return `<!doctype html>
<meta charset="utf-8">
<title>Hello from Node.js</title>
<style>body { font: 16px/1.5 system-ui, sans-serif; max-width: 40rem; margin: 3rem auto; padding: 0 1rem }</style>
<h1>Hello from Node.js</h1>
<p>A TypeScript program on Node.js, running in the machine in your browser, made this page. Times shown: ${visits}.</p>
<p>The same as JSON: <a href="/api/hello">/api/hello</a></p>
`;
}

server.listen(PORT, "0.0.0.0", () => console.log(`Listening on http://localhost:${PORT}`));
