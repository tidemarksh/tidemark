// What the SDK's Node.js tests share: the SDK from the repository's sources, a clock, the guest agent's answer, a line
// to stdout for the test to read (`RESULT {...}`), and an exit that does not wait for the machine's threads.
const root = new URL("../../", import.meta.url).pathname;
export const sdk = await import(`${root}packages/sdk/src/node/index.ts`);

const t0 = Date.now();
export const seconds = () => (Date.now() - t0) / 1000;
export const say = (text) => process.stderr.write(`[sdk test] ${seconds().toFixed(1)} s: ${text}\n`);

/** Run `cmd` in the guest's shell through its agent: its output, or the error (each try given up after `ms`). */
export async function sh(vm, cmd, ms = 60_000) {
  const r = await Promise.race([
    vm.exec("/bin/sh", ["-c", `${cmd} 2>&1`]),
    new Promise((_, no) => setTimeout(() => no(new Error(`no answer in ${ms / 1000} s: ${cmd}`)), ms)),
  ]);
  return { code: r.code, out: new TextDecoder().decode(r.stdout).trim() };
}

/** Wait until the guest agent answers (at most `ms`). */
export async function agent(vm, ms) {
  for (const until = Date.now() + ms; Date.now() < until;) {
    try {
      await sh(vm, "true", 3000);
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 1000));
    }
  }
  throw new Error(`the guest agent did not answer in ${ms / 1000} s`);
}

export function result(value) {
  process.stdout.write(`RESULT ${JSON.stringify(value)}\n`);
  process.exit(0);
}

process.on("unhandledRejection", (e) => {
  process.stdout.write(`RESULT ${JSON.stringify({ error: String(e?.stack ?? e) })}\n`);
  process.exit(1);
});
