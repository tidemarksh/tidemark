//! The web UI driven through Chromium's DevTools protocol (chromiumoxide): a Chromium of its own with a new profile,
//! the management pages (the relay, creating a machine) and a machine's tab (power, the terminal, the log).

use std::path::Path;
use std::time::{Duration, Instant};

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::page::{Page, ScreenshotParams};
use futures::StreamExt;
use serde_json::Value;

/// Helpers the pages are driven with: find by text, fill a form field as typing does (an input event).
const HELPERS: &str = r#"
const tm = {
  byText(selector, text, root = document) {
    return [...root.querySelectorAll(selector)].find((e) => e.textContent.trim().includes(text));
  },
  field(root, label) {
    const l = [...root.querySelectorAll("label.field")].find(
      (l) => l.querySelector(":scope > span")?.textContent.trim() === label);
    return l?.querySelector("input, select, textarea");
  },
  fill(el, value) {
    const proto = el instanceof HTMLSelectElement ? HTMLSelectElement.prototype
      : el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value").set.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  },
  click(selector, text, root = document) {
    const e = tm.byText(selector, text, root);
    if (!e) throw new Error(`nothing like ${selector} "${text}"`);
    e.click();
    return true;
  },
};
"#;

pub struct Web {
    browser: Browser,
    base: String,
    pub page: Page,
}

/// Wait until `f` gives something, polling.
pub async fn until<T, F: std::future::Future<Output = Option<T>>>(
    what: &str,
    timeout: Duration,
    mut f: impl FnMut() -> F,
) -> T {
    let t = Instant::now();
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(t.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Run `body` (JavaScript, `tm` in scope, may `await`) in the page; what it returns.
pub async fn js(page: &Page, body: &str) -> Value {
    let f = format!("async () => {{ {HELPERS}\n{body} }}");
    page.evaluate_function(f)
        .await
        .unwrap_or_else(|e| panic!("in the page: {e}\n{body}"))
        .into_value()
        .unwrap_or(Value::Null)
}

/// A machine to create: the start card (`card`: "From a cloud image", "Install from an ISO"; with its choice of where
/// the machine comes from after a colon, "Linux, light: A disk image") and an image on this
/// computer; its name, machine kind and display; for a cloud image, the user `alice` with `password`; one of the
/// dialog's sizes ("Small", "Medium", "Large"), or else 2 vCPUs and 2000 MiB.
#[derive(Clone, Copy)]
pub struct NewMachine<'a> {
    pub card: &'a str,
    pub image: &'a Path,
    pub name: &'a str,
    pub kind: &'a str,
    /// the Display field's choice, as the dialog shows it ("VirGL GPU"); "": the dialog's own
    pub display: &'a str,
    pub password: Option<&'a str>,
    pub size: Option<&'a str>,
    /// the processors, without a size (default 2; the memory is then 2000 MiB)
    pub cpus: Option<u32>,
    /// the cloud image's user-data as written (instead of the one the fields make)
    pub user_data: Option<&'a str>,
}

impl Web {
    /// Chromium (`TM_CHROMIUM`, default the `chromium` on PATH: `nix develop` has it) with a new profile in
    /// `profile`, on the web UI at `base`; headless unless `TM_BROWSER_HEAD` is set (the GPU's tests want the real GPU
    /// of a window: outside NixOS, Nix's Chromium may not find the host's GPU driver, and `TM_CHROMIUM` can name the
    /// host's Chromium).
    pub async fn launch(base: &str, profile: &Path) -> Web {
        let exe = std::env::var_os("TM_CHROMIUM")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                // (chromiumoxide wants a path, not a name to look up)
                std::env::split_paths(&std::env::var_os("PATH")?)
                    .map(|d| d.join("chromium"))
                    .find(|p| p.is_file())
            })
            .expect("no chromium on PATH (`nix develop` has it), and TM_CHROMIUM is not set");
        let mut config = BrowserConfig::builder()
            .chrome_executable(exe)
            .user_data_dir(profile)
            .window_size(1280, 900)
            .viewport(None)
            // (keys without their dashes: chromiumoxide adds them)
            .args([
                "disable-background-timer-throttling",
                "disable-renderer-backgrounding",
                "disable-backgrounding-occluded-windows",
                "no-first-run",
                // WebGPU for the guest's Vulkan (Chromium on Linux has it behind this flag)
                "enable-unsafe-webgpu",
            ]);
        config = if std::env::var_os("TM_BROWSER_HEAD").is_some() {
            config.with_head()
        } else {
            // (headless: SwiftShader's WebGPU, as WebGL is SwiftShader's there)
            config
                .new_headless_mode()
                .arg(("use-webgpu-adapter", "swiftshader"))
        };
        let (browser, mut handler) =
            Browser::launch(config.build().expect("a browser configuration"))
                .await
                .expect("Chromium starts");
        tokio::spawn(async move { while handler.next().await.is_some() {} });
        let page = browser.new_page(base).await.expect("the web UI");
        let web = Web {
            browser,
            base: base.to_string(),
            page,
        };
        web.wait_for("the machine list", "!!document.querySelector('table.grid')")
            .await;
        web
    }

    async fn wait_for(&self, what: &str, condition: &str) {
        until(what, Duration::from_secs(60), || async {
            js(&self.page, &format!("return {condition};"))
                .await
                .as_bool()
                .filter(|b| *b)
        })
        .await;
    }

    /// The relay this browser uses (the Network page's setting).
    pub async fn set_relay(&self, url: &str) {
        js(&self.page, "location.hash = '#/network';").await;
        self.wait_for(
            "the relay's settings",
            "!!document.querySelector('.relay-settings')",
        )
        .await;
        js(
            &self.page,
            &format!(
                r#"const r = document.querySelector(".relay-settings");
                   tm.fill(tm.field(r, "Relay URL"), {url:?});
                   await new Promise((f) => setTimeout(f, 200));
                   tm.click(".toolbar button", "Save", r);"#
            ),
        )
        .await;
        let saved = js(
            &self.page,
            "return localStorage.getItem('tidemark.relay') ?? '';",
        )
        .await;
        assert!(
            saved.as_str().is_some_and(|s| s.contains(url)),
            "the relay setting was not saved: {saved}"
        );
    }

    /// Let the default network out to the internet through the relay (the Network page's dialog).
    pub async fn enable_internet(&self) {
        js(&self.page, "location.hash = '#/network';").await;
        self.wait_for(
            "the networks",
            "!!document.querySelector('table.grid tbody tr')",
        )
        .await;
        js(
            &self.page,
            r#"const row = tm.byText("table.grid tbody tr", "Default");
               row.click();
               await new Promise((f) => setTimeout(f, 300));
               tm.click(".toolbar button", "Edit");
               await new Promise((f) => setTimeout(f, 500));
               const d = [...document.querySelectorAll("dialog.form-dialog")].find((d) => d.open);
               const box = tm.byText("label", "Out to the internet through the relay", d).querySelector("input");
               if (!box.checked) box.click();
               await new Promise((f) => setTimeout(f, 300));
               tm.click("footer button", "Save", d);"#,
        )
        .await;
        until("the network to go out through the relay", Duration::from_secs(30), || async {
            js(
                &self.page,
                r#"return tm.byText("table.grid tbody tr", "Default")?.innerText.includes("Through the relay");"#,
            )
            .await
            .as_bool()
            .filter(|b| *b)
        })
        .await;
    }

    /// Create a machine, not started, as `new` says. Its id.
    pub async fn create(&self, new: &NewMachine<'_>) -> String {
        let NewMachine {
            card,
            image,
            name,
            kind,
            display,
            password,
            size,
            cpus,
            user_data,
        } = *new;
        js(&self.page, "location.hash = '#/';").await;
        self.wait_for("the machine list", "!!document.querySelector('table.grid')")
            .await;
        js(
            &self.page,
            &format!(
                "const [CARD, FROM] = {card:?}.split(\": \");\n{}",
                r#"tm.click("button", "Create VM");
               await new Promise((f) => setTimeout(f, 300));
               tm.click("button.start-card", CARD);
               await new Promise((f) => setTimeout(f, 300));
               const d = document.querySelector("dialog.form-dialog");
               // (a card's choice of where the machine comes from: "Linux, light: A disk image")
               if (FROM) {
                 tm.byText("label", FROM, d).querySelector("input").click();
                 await new Promise((f) => setTimeout(f, 300));
               }
               const tab = tm.byText(".segmented button", "This device", d);
               if (tab) tab.click();"#
            ),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let input = self
            .page
            .find_element("dialog.form-dialog input[type=file]")
            .await
            .expect("the dialog's file input");
        self.page
            .execute(
                SetFileInputFilesParams::builder()
                    .file(image.to_string_lossy().to_string())
                    .backend_node_id(input.backend_node_id)
                    .build()
                    .unwrap(),
            )
            .await
            .expect("the image chosen");
        let password_js = password.map_or("null".to_string(), |p| format!("{p:?}"));
        let size_js = size.map_or("null".to_string(), |z| format!("{z:?}"));
        let cpus = cpus.unwrap_or(2);
        let user_data_js = user_data.map_or("null".to_string(), |u| format!("{u:?}"));
        js(
            &self.page,
            &format!(
                r#"const d = document.querySelector("dialog.form-dialog");
                   await new Promise((f) => setTimeout(f, 500));
                   const password = {password_js};
                   if (password !== null) {{
                     tm.fill(tm.field(d, "User name"), "alice");
                     tm.fill(tm.field(d, "Password"), password);
                   }}
                   const userData = {user_data_js};
                   if (userData !== null) {{
                     tm.click("button.disclosure", "Write the cloud-init files yourself", d);
                     await new Promise((f) => setTimeout(f, 300));
                     const own = tm.byText("label", "My own user-data", d);
                     own.querySelector("input").click();
                     await new Promise((f) => setTimeout(f, 300));
                     tm.fill(own.parentElement.querySelector("textarea"), userData);
                   }}
                   tm.fill(tm.field(d, "Name"), {name:?});
                   tm.click("button", "Advanced", d);
                   await new Promise((f) => setTimeout(f, 300));
                   // (a light machine has no machine kind to choose but its instruction set's)
                   const machine = tm.field(d, "Machine") ?? tm.field(d, "Instruction set");
                   if (machine) tm.fill(machine, {kind:?});
                   await new Promise((f) => setTimeout(f, 300));
                   const size = {size_js};
                   if (size !== null) {{
                     // (one of the sizes the dialog offers, chosen as a user does)
                     const choice = [...d.querySelectorAll("label.choice")].find(
                       (l) => l.querySelector(".choice-title")?.textContent.trim() === size);
                     if (!choice) throw new Error("no size " + size);
                     choice.querySelector("input").click();
                   }} else {{
                     tm.fill(tm.field(d, "vCPUs"), "{cpus}");
                     tm.fill(tm.field(d, "Memory (MiB)"), "2000");
                   }}
                   // (no display named: the dialog's own choice)
                   const display = {display:?} === "" ? null : tm.field(d, "Display");
                   if (display) {{
                     const option = [...display.options].find((o) => o.textContent.trim() === {display:?});
                     tm.fill(display, option.value);
                   }}
                   const start = tm.byText("label", "Start the machine when it is created", d)?.querySelector("input");
                   if (start?.checked) start.click();
                   await new Promise((f) => setTimeout(f, 300));
                   const create = tm.byText("footer button", "Create", d);
                   if (create.disabled) throw new Error("Create is disabled: " + d.innerText.slice(0, 2000));
                   create.click();"#
            ),
        )
        .await;
        // (the image is imported into the machine's disk: a few hundred MB, or several GB in a disk of tens of GB)
        until("the machine to be created", Duration::from_secs(3600), || async {
            let v = js(
                &self.page,
                &format!(
                    r#"if (document.querySelector(".task-failed")) return "failed: " + document.body.innerText.slice(0, 1500);
                       const vms = await (await navigator.storage.getDirectory()).getDirectoryHandle("vms", {{ create: true }});
                       for await (const [id, h] of vms.entries()) {{
                         try {{
                           const c = JSON.parse(await (await (await h.getFileHandle("config.json")).getFile()).text());
                           if (c.name === {name:?} && !document.querySelector(".task-running")) return id;
                         }} catch {{}}
                       }}
                       return null;"#
                ),
            )
            .await;
            v.as_str().map(|s| {
                assert!(!s.starts_with("failed"), "creating {name}: {s}");
                s.to_string()
            })
        })
        .await
    }

    /// The machine's tab (in a page of its own); what it shows when something fails is kept in `dir`.
    pub async fn open_machine(&self, id: &str, dir: &Path) -> Machine {
        self.open_machine_with(id, dir, &[]).await
    }

    /// The machine's tab with its parameters (as `virgl-check`); with `TM_BROWSER_DESCRIBE=<seconds>`, also the tab's
    /// `describe` (the machine's state in its log when the guest's console stays silent that long).
    pub async fn open_machine_with(&self, id: &str, dir: &Path, parameters: &[&str]) -> Machine {
        let mut parameters: Vec<String> = parameters.iter().map(|p| p.to_string()).collect();
        if let Ok(seconds) = std::env::var("TM_BROWSER_DESCRIBE") {
            parameters.push(format!("describe={seconds}"));
        }
        let query = if parameters.is_empty() {
            String::new()
        } else {
            format!("?{}", parameters.join("&"))
        };
        let page = self
            .browser
            .new_page(format!("{}{query}#/machine/{id}", self.base))
            .await
            .expect("the machine's tab");
        let m = Machine {
            page,
            dir: dir.to_path_buf(),
        };
        until("the machine's tab", Duration::from_secs(60), || async {
            js(&m.page, "return !!document.querySelector('.machine-bar');")
                .await
                .as_bool()
                .filter(|b| *b)
        })
        .await;
        m
    }
}

/// A machine's tab.
pub struct Machine {
    pub page: Page,
    /// where what is seen when something fails is kept
    pub dir: std::path::PathBuf,
}

impl Machine {
    /// With `TM_BROWSER_KEEP` set, a wait that timed out leaves the machine running for an hour before the test fails
    /// (its browser's profile is `dir/profile`: DevToolsActivePort there), to look into it.
    async fn hold(&self) {
        if std::env::var_os("TM_BROWSER_KEEP").is_some() {
            eprintln!(
                "kept running for an hour: {}",
                self.dir.join("profile").display()
            );
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }

    /// Keep what the tab shows (the terminal's text, the machine's log, a screenshot) in `dir`, as `<name>.*`.
    pub async fn keep(&self, name: &str) {
        let _ = std::fs::write(
            self.dir.join(format!("{name}-terminal.txt")),
            self.terminal().await.join("\n"),
        );
        let _ = std::fs::write(self.dir.join(format!("{name}-log.txt")), self.log().await);
        self.screenshot(&self.dir.join(format!("{name}.png"))).await;
    }

    /// Fail (keeping what the tab shows) unless `got` is `want`.
    pub async fn expect<T: PartialEq<U> + std::fmt::Debug, U: std::fmt::Debug>(
        &self,
        what: &str,
        got: T,
        want: U,
    ) {
        if got != want {
            self.keep("failed").await;
            panic!(
                "{what}: got {got:?}, want {want:?} (kept in {})",
                self.dir.display()
            );
        }
    }

    /// Wait until a line of the terminal satisfies `want`; that line. Fails (keeping what the tab shows) after
    /// `timeout`.
    pub async fn wait_line(
        &self,
        what: &str,
        timeout: Duration,
        want: impl Fn(&str) -> bool,
    ) -> String {
        let t = Instant::now();
        loop {
            if let Some(l) = self.terminal().await.into_iter().find(|l| want(l)) {
                return l;
            }
            if t.elapsed() > timeout {
                self.keep("failed").await;
                self.hold().await;
                panic!(
                    "timed out waiting for {what} (kept in {})",
                    self.dir.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    pub async fn status(&self) -> String {
        js(
            &self.page,
            "return document.querySelector('.machine-bar .status')?.innerText ?? '';",
        )
        .await
        .as_str()
        .unwrap_or_default()
        .to_string()
    }

    /// Wait until the machine's state is `want`. Fails (keeping what the tab shows: its log) after `timeout`.
    pub async fn wait_status(&self, want: &str, timeout: Duration) {
        let t = Instant::now();
        while !self.status().await.contains(want) {
            if t.elapsed() > timeout {
                self.keep("failed").await;
                panic!(
                    "timed out waiting for the machine to be {want} (kept in {})",
                    self.dir.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Start it (or resume it, if it is suspended).
    pub async fn start(&self) {
        js(
            &self.page,
            r##"tm.click("button", "Power");
               await new Promise((f) => setTimeout(f, 200));
               tm.click("#power-menu button", "Start");"##,
        )
        .await;
        self.wait_status("Running", Duration::from_secs(120)).await;
    }

    pub async fn power_off(&self) {
        js(
            &self.page,
            r##"tm.click("button", "Power");
               await new Promise((f) => setTimeout(f, 200));
               tm.click("#power-menu button", "Power off");"##,
        )
        .await;
        self.wait_status("Stopped", Duration::from_secs(120)).await;
    }

    pub async fn click(&self, button: &str) {
        js(
            &self.page,
            &format!("tm.click('.machine-bar button', {button:?});"),
        )
        .await;
    }

    /// Samples of the screen (the canvas, shown or not): an `n`×`n` grid over its middle half, each pixel's RGB as one
    /// number; none if there is no picture.
    /// Whether the screen (the canvas) shows anything: a pixel that is not black.
    pub async fn screen_lit(&self) -> bool {
        js(
            &self.page,
            "const c = document.querySelector('canvas.screen');
             if (!c || !c.width || !c.height) return false;
             const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data;
             for (let k = 0; k < d.length; k += 4) if (d[k] | d[k + 1] | d[k + 2]) return true;
             return false;",
        )
        .await
        .as_bool()
        .unwrap_or(false)
    }

    pub async fn screen_samples(&self, n: u32) -> Vec<u32> {
        let v = js(
            &self.page,
            &format!(
                "const c = document.querySelector('canvas.screen');
                 if (!c || !c.width || !c.height) return [];
                 const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data;
                 const out = [];
                 for (let j = 0; j < {n}; j++) for (let i = 0; i < {n}; i++) {{
                   const x = Math.floor(c.width * (0.25 + 0.5 * i / {n}));
                   const y = Math.floor(c.height * (0.25 + 0.5 * j / {n}));
                   const k = (y * c.width + x) * 4;
                   out.push(d[k] << 16 | d[k + 1] << 8 | d[k + 2]);
                 }}
                 return out;"
            ),
        )
        .await;
        v.as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(|x| x.as_u64())
                .map(|x| x as u32)
                .collect()
        })
    }

    /// The terminal's lines as shown (trailing spaces and empty lines taken out).
    pub async fn terminal(&self) -> Vec<String> {
        let t = js(
            &self.page,
            "return document.querySelector('.terminal')?.innerText ?? '';",
        )
        .await;
        t.as_str()
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim_end().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    }

    /// Type `text` and Enter into the terminal.
    pub async fn line(&self, text: &str) {
        let t = self
            .page
            .find_element(".terminal")
            .await
            .expect("the terminal");
        t.click().await.unwrap();
        if !text.is_empty() {
            t.type_str(text).await.unwrap();
        }
        t.press_key("Enter").await.unwrap();
    }

    /// Put `bytes` into the file `name` in the guest's working directory: typed as base64, in lines the terminal takes
    /// whole (the tty's line is at most 4095 characters).
    pub async fn upload(&self, name: &str, bytes: &[u8]) {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for c in bytes.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..4 {
                text.push(if k <= c.len() {
                    DIGITS[(n >> (18 - 6 * k) & 63) as usize] as char
                } else {
                    '='
                });
            }
        }
        self.line(&format!("rm -f {name}.b64")).await;
        for piece in text.as_bytes().chunks(3000) {
            self.line(&format!(
                "echo {} >> {name}.b64",
                std::str::from_utf8(piece).unwrap()
            ))
            .await;
        }
        self.line(&format!("base64 -d {name}.b64 > {name}")).await;
    }

    /// Log in on the serial console.
    pub async fn login(&self, user: &str, password: &str) {
        for _ in 0..5 {
            self.line("").await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            if !self
                .terminal()
                .await
                .last()
                .is_some_and(|l| l.ends_with("login:"))
            {
                continue;
            }
            self.line(user).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            self.line(password).await;
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(60) {
                if self
                    .terminal()
                    .await
                    .last()
                    .is_some_and(|l| l.ends_with("$"))
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        panic!("could not log in: {:?}", self.terminal().await);
    }

    /// Run a shell command (its output must fit the terminal); its output's lines: those between the markers the
    /// command prints before and after it (whole lines: the command as typed may wrap anywhere). The terminal as it
    /// was is kept as `command-<n>.txt`.
    pub async fn run(&self, n: u32, command: &str, timeout: Duration) -> Vec<String> {
        let (begin, end) = (format!("TM-BEGIN-{n}"), format!("TM-END-{n}"));
        self.line(&format!("clear; echo {begin}; {command}; echo {end}"))
            .await;
        let t = Instant::now();
        let lines = loop {
            let lines = self.terminal().await;
            if lines.contains(&end) {
                break lines;
            }
            if t.elapsed() > timeout {
                self.keep("failed").await;
                self.hold().await;
                panic!(
                    "timed out waiting for the end of {command:?} (kept in {})",
                    self.dir.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let _ = std::fs::write(self.dir.join(format!("command-{n}.txt")), lines.join("\n"));
        let last = lines.iter().rposition(|l| *l == end).unwrap();
        let first = lines[..last]
            .iter()
            .rposition(|l| *l == begin)
            .map_or(0, |k| k + 1);
        // (the kernel's messages and systemd's status lines go to the serial port, the session may be on the virtio
        // console: the terminal shows both)
        let kernel = |l: &str| {
            l.strip_prefix('[')
                .and_then(|r| r.split_once(']'))
                .is_some_and(|(t, _)| t.trim().parse::<f64>().is_ok())
        };
        let systemd = |l: &str| {
            let status = l
                .strip_prefix('[')
                .and_then(|r| r.split_once(']'))
                .is_some_and(|(t, _)| {
                    matches!(t.trim(), "OK" | "FAILED" | "DEPEND" | "TIME" | "INFO")
                        || (!t.trim().is_empty() && t.trim().chars().all(|c| c == '*' || c == ' '))
                });
            let action = l.starts_with("         ")
                && [
                    "Starting ",
                    "Stopping ",
                    "Mounting ",
                    "Unmounting ",
                    "Activating ",
                    "Reloading ",
                ]
                .iter()
                .any(|w| l.trim_start().starts_with(w));
            status || action
        };
        lines[first..last]
            .iter()
            .filter(|l| !kernel(l) && !systemd(l))
            .cloned()
            .collect()
    }

    /// The machine's log, as the tab shows it.
    pub async fn log(&self) -> String {
        js(
            &self.page,
            r#"if (!document.querySelector(".log")) tm.click("button", "Show log");
               await new Promise((f) => setTimeout(f, 300));
               return document.querySelector(".log")?.innerText ?? "";"#,
        )
        .await
        .as_str()
        .unwrap_or_default()
        .to_string()
    }

    /// Type `text` on the screen's keyboard (letters, digits, space; a newline is Enter), as key presses the machine
    /// takes (the page's handlers read the key's code).
    pub async fn keys(&self, text: &str) {
        js(
            &self.page,
            &format!(
                r#"const c = document.querySelector("canvas.screen");
                   c.focus();
                   const code = (ch) => ch === "\n" ? "Enter" : ch === " " ? "Space"
                     : /[a-z]/.test(ch) ? "Key" + ch.toUpperCase() : "Digit" + ch;
                   for (const ch of {text:?}) {{
                     c.dispatchEvent(new KeyboardEvent("keydown", {{ code: code(ch), bubbles: true }}));
                     await new Promise((f) => setTimeout(f, 120));
                     c.dispatchEvent(new KeyboardEvent("keyup", {{ code: code(ch), bubbles: true }}));
                     await new Promise((f) => setTimeout(f, 250));
                   }}"#
            ),
        )
        .await;
    }

    pub async fn screenshot(&self, path: &Path) {
        let png = self
            .page
            .screenshot(ScreenshotParams::builder().build())
            .await
            .expect("a screenshot");
        std::fs::write(path, png).unwrap();
    }
}
