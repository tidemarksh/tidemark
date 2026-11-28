// The browser's check of the program product's kernel: serves tests/user/browser (Vite, cross-origin isolated) with
// the kernels and an initramfs, opens it in headless Chromium, and prints what the page sends back (its console and
// why the machine stopped). `node tests/user/browser/run.mjs <directory of the kernels> <directory of the engine's
// modules> <directory of the devices' modules> <initramfs> <MiB> [command line]`; TM_BROWSER=firefox opens it in Firefox (TM_FIREFOX names another),
// otherwise Chromium (TM_CHROMIUM).
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createServer } from "vite-plus";

const [kernels, engines, devices, initramfs, mib = "256", commandLine = "console=hvc0"] = process.argv.slice(2);
const here = import.meta.dirname;
const isolation = { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" };

let done = () => {};
const result = new Promise((resolve) => (done = resolve));
const server = await createServer({
  root: here,
  configFile: false,
  logLevel: "error",
  server: { port: 0, headers: isolation, fs: { allow: [join(here, "../../..")] } },
  plugins: [
    {
      name: "tm-user-files",
      configureServer(s) {
        s.middlewares.use((req, res, next) => {
          const file = req.url?.startsWith("/kernel/")
            ? join(kernels, req.url.slice("/kernel/".length))
            : req.url?.startsWith("/engine/")
              ? join(engines, req.url.slice("/engine/".length))
              : req.url?.startsWith("/user/")
                ? join(devices, req.url.slice("/user/".length))
                : req.url === "/initramfs.cpio"
                  ? initramfs
                  : undefined;
          if (file) {
            for (const [k, v] of Object.entries(isolation)) res.setHeader(k, v);
            res.setHeader("Content-Type", "application/octet-stream");
            res.end(readFileSync(file));
          } else if (req.url === "/result" && req.method === "POST") {
            let body = "";
            req.on("data", (c) => (body += c));
            req.on("end", () => {
              res.end("ok");
              done(body);
            });
          } else next();
        });
      },
    },
  ],
});
await server.listen();
const url = `${server.resolvedUrls?.local[0]}?mib=${mib}&cmdline=${encodeURIComponent(commandLine)}`;
const firefox = process.env.TM_BROWSER === "firefox";
const profile = mkdtempSync(join(tmpdir(), "tm-user-browser-"));
const browser = firefox
  ? spawn(process.env.TM_FIREFOX ?? "firefox", ["--headless", "--no-remote", "--profile", profile, url])
  : spawn(process.env.TM_CHROMIUM ?? "chromium", [
      "--headless=new",
      `--user-data-dir=${profile}`,
      "--no-first-run",
      "--disable-gpu",
      url,
    ]);
const timeout = setTimeout(() => done(JSON.stringify({ why: "no result in 120 s" })), 120_000);
const r = JSON.parse(await result);
clearTimeout(timeout);
process.stdout.write(
  `[host] ${firefox ? "Firefox" : "Chromium"}: a ${r.width}-bit memory of ${mib} MiB\n${r.console ?? ""}`,
);
process.stdout.write(`\n[host] the machine stopped: ${r.why}\n`);
browser.kill();
await server.close();
rmSync(profile, { recursive: true, force: true });
