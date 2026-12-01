// A machine of KIND from IMAGE (a path) logs in through cloud-init, and its guest agent runs a command.
import { agent, result, say, sdk, seconds, sh } from "./lib.mjs";

const [kind, image] = process.argv.slice(2);
const vm = await sdk.createMachine({
  kind,
  cpus: 2,
  memoryMib: 2048,
  disks: [{ image, sizeGib: 8 }],
  cloudInit: { user: "dev", password: "dev" },
});
let text = "";
let login = null;
vm.on("console", (b) => {
  text += new TextDecoder().decode(b);
  if (login === null && /login: ?$/m.test(text)) login = seconds();
});
await vm.start();
await agent(vm, 900_000);
say(`the agent answers (the login prompt after ${login} s)`);
const machine = (await sh(vm, "uname -m")).out;
vm.stop();
vm.dispose();
result({ login, agent: seconds(), machine });
