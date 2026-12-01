// A prepared machine (DIR: tidemark prepare's output), served over HTTP here, resumed through prepared(url): how long
// until its server answers on PORT, and what it answers on PATH; with COMMAND, run first in the guest (its agent).
import { createReadStream, statSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

import { agent, result, say, sdk, seconds, sh } from "./lib.mjs";

const [dir, port, path, command] = process.argv.slice(2);
const server = createServer((req, res) => {
  const file = join(dir, decodeURIComponent(new URL(req.url, "http://x").pathname));
  let size;
  try {
    size = statSync(file).size;
  } catch {
    res.writeHead(404).end();
    return;
  }
  const range = /bytes=(\d+)-(\d*)/.exec(req.headers.range ?? "");
  if (range) {
    const start = Number(range[1]);
    const end = range[2] ? Number(range[2]) : size - 1;
    res.writeHead(206, { "Content-Range": `bytes ${start}-${end}/${size}`, "Content-Length": end - start + 1 });
    createReadStream(file, { start, end }).pipe(res);
  } else {
    res.writeHead(200, { "Content-Length": size });
    createReadStream(file).pipe(res);
  }
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const url = `http://127.0.0.1:${server.address().port}/`;
const vm = await sdk.createMachine(await sdk.prepared(url));
const made = seconds();
await vm.start();
const started = seconds();
let ran = null;
if (command) {
  await agent(vm, 60_000);
  ran = await sh(vm, command, 120_000);
  say(`${command}: ${JSON.stringify(ran)}`);
}
let answer = null;
for (const until = Date.now() + 120_000; Date.now() < until && answer === null;) {
  try {
    const r = await vm.port(Number(port)).fetch(path, { signal: AbortSignal.timeout(3000) });
    answer = { status: r.status, body: (await r.text()).slice(0, 200) };
  } catch {
    await new Promise((r) => setTimeout(r, 500));
  }
}
say(`answered: ${JSON.stringify(answer)}`);
const answered = seconds();
vm.stop();
vm.dispose();
server.close();
result({ made, started, answered, ran, answer });
