// A machine of KIND from IMAGE (a path) runs a UDP echo server (Python's, which the cloud image has), and the program
// exchanges datagrams with its port through `port(n).udp()`: each comes back whole, one datagram at a time, as the
// server sent it.
import { agent, result, say, sdk, sh } from "./lib.mjs";

const [kind, image] = process.argv.slice(2);
const vm = await sdk.createMachine({
  kind,
  cpus: 2,
  memoryMib: 2048,
  disks: [{ image, sizeGib: 8 }],
  cloudInit: { user: "dev", password: "dev" },
});
await vm.start();
await agent(vm, 900_000);
say("the agent answers");
await vm.writeFile(
  "/tmp/echo.py",
  [
    "import socket",
    "s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)",
    "s.bind(('0.0.0.0', 7777))",
    "while True:",
    "    d, a = s.recvfrom(65535)",
    "    s.sendto(b'echo:' + d, a)",
    "",
  ].join("\n"),
);
await sh(vm, "nohup python3 /tmp/echo.py >/dev/null 2>&1 &");
for (let k = 0; (await sh(vm, "ss -Huln 'sport = :7777'")).out === ""; k++) {
  if (k === 60) throw new Error("the echo server does not listen");
  await new Promise((r) => setTimeout(r, 1000));
}
say("the echo server listens");
const exchange = await vm.port(7777).udp();
const answers = [];
exchange.onData((d) => answers.push(d));
// (of 1, 1000 and 1400 bytes, each of its own letter: three datagrams, not one stream)
const sent = [1, 1000, 1400].map((n, k) => new TextEncoder().encode(String.fromCharCode(97 + k).repeat(n)));
for (const d of sent) exchange.send(d);
for (const until = Date.now() + 30_000; answers.length < sent.length && Date.now() < until;) {
  await new Promise((r) => setTimeout(r, 100));
}
exchange.close();
const prefix = new TextEncoder().encode("echo:");
const same = (a, b) => a !== null && a.length === b.length && a.every((x, k) => x === b[k]);
vm.stop();
vm.dispose();
result({
  answers: answers.map((a, k) => ({
    bytes: a?.length ?? null,
    same: k < sent.length && same(a, new Uint8Array([...prefix, ...sent[k]])),
  })),
});
