// Authentic macOS Sequoia System Settings with full-height translucent sidebar behind Traffic Lights.

import { Cpu, ExternalLink, Gauge, Info, Palette, Terminal } from "@lucide/solid";
import { For, Match, Switch, createSignal } from "solid-js";

import wallpaperDark from "../assets/wallpaper-dark.jpg";
import wallpaperLight from "../assets/wallpaper-light.jpg";
import { MacAppIcon } from "../components/MacIcons.tsx";
import { ARCH_LIST, useRuntime } from "../runtime/machine.tsx";
import { type TerminalProfileId, useWm } from "../wm/store.tsx";

type SettingsPane = "about" | "isa" | "appearance" | "sdk" | "benchmarks";

const PANE_TITLES: Record<SettingsPane, string> = {
  about: "About This Linux",
  isa: "Architecture (ISA)",
  appearance: "Appearance & Terminal",
  sdk: "SDK & CLI",
  benchmarks: "Benchmarks",
};

const TERM_PROFILES: { id: TerminalProfileId; name: string; desc: string }[] = [
  { id: "pro", name: "Pro", desc: "Translucent dark glass charcoal" },
  { id: "basic", name: "Basic", desc: "Classic macOS crisp light" },
  { id: "homebrew", name: "Homebrew", desc: "Classic green-on-black terminal" },
  { id: "ocean", name: "Ocean", desc: "Deep translucent marine blue" },
];

export function AboutApp() {
  const rt = useRuntime();
  const wm = useWm();
  const [pane, setPane] = createSignal<SettingsPane>("about");

  return (
    <div class="mac-settings">
      <aside class="mac-sidebar mac-drag-region">
        <div class="mac-sidebar-tl-space" />
        <div class="mac-settings-profile">
          <MacAppIcon kind="vm" size={32} />
          <div>
            <strong>Tidemark</strong>
            <span>{rt.archInfo().short} · Debian 13</span>
          </div>
        </div>

        <button
          type="button"
          class={["mac-sidebar-item", { active: pane() === "about" }]}
          onClick={() => setPane("about")}
        >
          <Info size={14} class="mac-blue" />
          <span>About</span>
        </button>
        <button type="button" class={["mac-sidebar-item", { active: pane() === "isa" }]} onClick={() => setPane("isa")}>
          <Cpu size={14} class="mac-orange" />
          <span>Architecture</span>
        </button>
        <button
          type="button"
          class={["mac-sidebar-item", { active: pane() === "appearance" }]}
          onClick={() => setPane("appearance")}
        >
          <Palette size={14} class="mac-purple" />
          <span>Appearance</span>
        </button>
        <button type="button" class={["mac-sidebar-item", { active: pane() === "sdk" }]} onClick={() => setPane("sdk")}>
          <Terminal size={14} class="mac-green" />
          <span>SDK &amp; CLI</span>
        </button>
        <button
          type="button"
          class={["mac-sidebar-item", { active: pane() === "benchmarks" }]}
          onClick={() => setPane("benchmarks")}
        >
          <Gauge size={14} class="mac-blue" />
          <span>Benchmarks</span>
        </button>
      </aside>

      <div class="mac-settings-main">
        <div class="mac-unified-bar mac-drag-region">
          <span class="mac-unified-title">{PANE_TITLES[pane()]}</span>
        </div>

        <div class="mac-scroll">
          <Switch>
            <Match when={pane() === "about"}>
              <div class="mac-about-center">
                <MacAppIcon kind="vm" size={72} />
                <h2>Tidemark</h2>
                <p class="muted">Unmodified x86-64, Arm64 &amp; RISC-V Linux in WebAssembly</p>
              </div>

              <div class="mac-group-box">
                <div class="mac-setting-row">
                  <span>Guest OS</span>
                  <span class="muted">{rt.identity()?.os ?? "Debian GNU/Linux 13 (trixie)"}</span>
                </div>
                <div class="mac-setting-row">
                  <span>Kernel</span>
                  <span class="muted mono-num">{rt.identity()?.kernel ?? "Linux Wasm"}</span>
                </div>
                <div class="mac-setting-row">
                  <span>Architecture</span>
                  <span class="muted mono-num">
                    {rt.archInfo().short} ({rt.archInfo().cpuModel})
                  </span>
                </div>
                <div class="mac-setting-row">
                  <span>Processors &amp; Memory</span>
                  <span class="muted mono-num">
                    {rt.stats()?.cpus ?? 4} vCPU ·{" "}
                    {rt.stats() ? `${Math.round(rt.stats()!.memory.totalKb / 1024)} MiB` : "2048 MiB"}
                  </span>
                </div>
                <div class="mac-setting-row">
                  <span>License</span>
                  <span class="muted">MIT or Apache-2.0</span>
                </div>
              </div>

              <div class="mac-btn-row">
                <a class="mac-btn primary" href="https://vm.tidemark.sh/" target="_blank" rel="noopener">
                  Open VM Manager <ExternalLink size={12} />
                </a>
                <a class="mac-btn" href="https://play.tidemark.sh/" target="_blank" rel="noopener">
                  Classic Demos <ExternalLink size={12} />
                </a>
                <a class="mac-btn" href="https://github.com/tidemarksh/tidemark" target="_blank" rel="noopener">
                  GitHub <ExternalLink size={12} />
                </a>
              </div>
            </Match>

            <Match when={pane() === "isa"}>
              <p class="muted small-note">
                Switch guest CPU architectures live without reloading the page. Every architecture runs unmodified
                Debian 13 binaries translated to WebAssembly:
              </p>
              <div class="mac-group-box">
                <For each={ARCH_LIST} keyed={(a) => a.id}>
                  {(item) => (
                    <div class="mac-setting-row">
                      <div>
                        <strong class="mono-num">{item().short}</strong>
                        <div class="muted">
                          {item().label} · {item().cpuModel} · <code>{item().kind}</code>
                        </div>
                      </div>
                      <button
                        type="button"
                        class={["mac-btn", { primary: rt.arch() === item().id }]}
                        onClick={() => {
                          if (item().id !== rt.arch()) void rt.switchArch(item().id);
                        }}
                      >
                        {rt.arch() === item().id ? "Active" : "Switch"}
                      </button>
                    </div>
                  )}
                </For>
              </div>
            </Match>

            <Match when={pane() === "appearance"}>
              <div class="mac-group-box">
                <div class="mac-setting-row">
                  <span>Appearance</span>
                  <div class="mac-seg">
                    <button
                      type="button"
                      class={["mac-seg-btn", { active: wm.theme() === "light" }]}
                      onClick={() => wm.setThemeMode("light")}
                    >
                      Light
                    </button>
                    <button
                      type="button"
                      class={["mac-seg-btn", { active: wm.theme() === "dark" }]}
                      onClick={() => wm.setThemeMode("dark")}
                    >
                      Dark
                    </button>
                  </div>
                </div>
                <div class="mac-setting-row">
                  <span>Terminal Profile</span>
                  <div class="mac-seg">
                    <For each={TERM_PROFILES} keyed={(p) => p.id}>
                      {(p) => (
                        <button
                          type="button"
                          class={["mac-seg-btn", { active: wm.terminalProfile() === p().id }]}
                          title={p().desc}
                          onClick={() => wm.setTerminalProfile(p().id)}
                        >
                          {p().name}
                        </button>
                      )}
                    </For>
                  </div>
                </div>
                <div class="mac-setting-row">
                  <span>Terminal Font Size</span>
                  <div class="mac-btn-row">
                    <button
                      type="button"
                      class="mac-btn"
                      onClick={() => wm.setTerminalFontSize(wm.terminalFontSize() - 1)}
                    >
                      −
                    </button>
                    <span class="mono-num">{wm.terminalFontSize()} px</span>
                    <button
                      type="button"
                      class="mac-btn"
                      onClick={() => wm.setTerminalFontSize(wm.terminalFontSize() + 1)}
                    >
                      +
                    </button>
                  </div>
                </div>
              </div>

              <div class="mac-wp-grid">
                <button
                  type="button"
                  class={[
                    "mac-wp-card",
                    { active: wm.wallpaper() === "light" || (wm.wallpaper() === "auto" && wm.theme() === "light") },
                  ]}
                  onClick={() => {
                    wm.setWallpaperMode("light");
                    wm.setThemeMode("light");
                  }}
                >
                  <img src={wallpaperLight} alt="Daylight Silk" />
                  <span>Daylight Silk</span>
                </button>
                <button
                  type="button"
                  class={[
                    "mac-wp-card",
                    { active: wm.wallpaper() === "dark" || (wm.wallpaper() === "auto" && wm.theme() === "dark") },
                  ]}
                  onClick={() => {
                    wm.setWallpaperMode("dark");
                    wm.setThemeMode("dark");
                  }}
                >
                  <img src={wallpaperDark} alt="Midnight Velvet" />
                  <span>Midnight Velvet</span>
                </button>
              </div>
            </Match>

            <Match when={pane() === "sdk"}>
              <pre class="mac-code-block">{`# Run a light Debian machine in your terminal
npx @tidemarksh/sdk --arch ${rt.arch()}

# Or embed in any browser page or Node.js app
import { createMachine } from "@tidemarksh/sdk";

const vm = await createMachine({
  kind: "${rt.archInfo().kind}",
  disks: [{ image, sizeGib: 8 }],
});
await vm.start();`}</pre>
              <div class="mac-btn-row">
                <a
                  class="mac-btn primary"
                  href="https://github.com/tidemarksh/tidemark/blob/main/docs/sdk/README.md"
                  target="_blank"
                  rel="noopener"
                >
                  Read SDK Guide <ExternalLink size={12} />
                </a>
                <a
                  class="mac-btn"
                  href="https://github.com/tidemarksh/tidemark/blob/main/docs/cli/README.md"
                  target="_blank"
                  rel="noopener"
                >
                  CLI Reference <ExternalLink size={12} />
                </a>
              </div>
            </Match>

            <Match when={pane() === "benchmarks"}>
              <div class="mac-group-box">
                <table class="mac-table striped">
                  <thead>
                    <tr>
                      <th>Benchmark</th>
                      <th class="right">QEMU KVM</th>
                      <th class="right">QEMU TCG</th>
                      <th class="right">Tidemark PC</th>
                      <th class="right">Tidemark Light</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr>
                      <td>Boot to login prompt</td>
                      <td class="right mono-num">37</td>
                      <td class="right mono-num">74–75</td>
                      <td class="right mono-num">60–61</td>
                      <td class="right mono-num">26–30</td>
                    </tr>
                    <tr>
                      <td>Perl: sum over 3,000,000</td>
                      <td class="right mono-num">0.20</td>
                      <td class="right mono-num">1.05</td>
                      <td class="right mono-num">1.10</td>
                      <td class="right mono-num">0.95</td>
                    </tr>
                    <tr>
                      <td>Shell loop (100,000 steps)</td>
                      <td class="right mono-num">0.31</td>
                      <td class="right mono-num">2.31–2.39</td>
                      <td class="right mono-num">2.33</td>
                      <td class="right mono-num">2.25</td>
                    </tr>
                    <tr>
                      <td>Python: JSON of 2,000 lists</td>
                      <td class="right mono-num">0.2–0.3</td>
                      <td class="right mono-num">2.31–2.52</td>
                      <td class="right mono-num">1.90–1.92</td>
                      <td class="right mono-num">1.82–2.03</td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </Match>
          </Switch>
        </div>
      </div>
    </div>
  );
}
