// Built-in browser preview fetcher for local dev / LAN access when wildcard Portal subdomains
// (`*.portal.tm.localhost` / `*-portal.tidemark.sh`) are not available.
// Talks directly to the Linux guest TCP port through `vm.port(port).fetch()` and produces a
// sandboxed `srcdoc` HTML document with link/form navigation bridged back to the browser chrome.

import type { Machine } from "@tidemarksh/sdk";

export interface GuestUrl {
  port: number;
  path: string;
}

export interface RenderedPage {
  url: GuestUrl;
  title: string;
  status: number;
  statusText: string;
  contentType: string;
  srcdoc: string;
}

/** Parse flexible address-bar inputs like `8080`, `:8080/foo`, `localhost:8080/bar`, `http://127.0.0.1:8081`. */
export function parseGuestAddress(raw: string): GuestUrl | null {
  const s = raw.trim();
  if (!s) return null;

  // Bare port number or `:port/path`
  const bare = /^:?(\d{1,5})(\/.*)?$/.exec(s);
  if (bare) {
    const port = Number(bare[1]);
    if (port >= 1 && port <= 65535) return { port, path: bare[2] || "/" };
    return null;
  }

  // Hostname with optional scheme
  const withScheme = /^[a-z]+:\/\//i.test(s) ? s : `http://${s}`;
  try {
    const u = new URL(withScheme);
    if (!["localhost", "127.0.0.1", "0.0.0.0"].includes(u.hostname)) return null;
    const port = Number(u.port || 80);
    if (port < 1 || port > 65535) return null;
    return { port, path: (u.pathname || "/") + u.search + u.hash };
  } catch {
    return null;
  }
}

export function formatGuestUrl(u: GuestUrl): string {
  const p = u.path.startsWith("/") ? u.path : `/${u.path}`;
  return `http://localhost:${u.port}${p}`;
}

function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function resolveRelativePath(basePath: string, href: string): string | null {
  if (!href || href.startsWith("#") || /^(mailto:|javascript:|data:|blob:)/i.test(href)) return null;
  try {
    const base = new URL(basePath.startsWith("/") ? basePath : `/${basePath}`, "http://localhost/");
    const resolved = new URL(href, base);
    if (resolved.hostname !== "localhost" && resolved.hostname !== "127.0.0.1") return null;
    return resolved.pathname + resolved.search + resolved.hash;
  } catch {
    return null;
  }
}

function uint8ToBase64(bytes: Uint8Array): string {
  let bin = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}

async function fetchAsDataUri(vm: Machine, port: number, path: string, fallbackMime: string): Promise<string | null> {
  try {
    const r = await vm.port(port).fetch(path, { signal: AbortSignal.timeout(4000) });
    if (!r.ok) return null;
    const mime = (r.headers.get("content-type") ?? fallbackMime).split(";")[0].trim() || fallbackMime;
    const buf = new Uint8Array(await r.arrayBuffer());
    if (buf.byteLength > 2 * 1024 * 1024) return null;
    return `data:${mime};base64,${uint8ToBase64(buf)}`;
  } catch {
    return null;
  }
}

/** Small bridge script injected into sandboxed srcdoc pages so links and forms navigate inside the browser window. */
function buildNavBridgeScript(tabId: string, port: number, currentPath: string): string {
  return `<script>
(function(){
  var TAB=${JSON.stringify(tabId)};
  var PORT=${port};
  var CUR=${JSON.stringify(currentPath)};
  function toGuest(href){
    if(!href || href[0]==='#') return null;
    if(/^(mailto:|javascript:|data:|blob:)/i.test(href)) return null;
    try{
      var base=new URL(CUR.charAt(0)==='/'?CUR:'/'+CUR,'http://localhost:'+PORT+'/');
      var u=new URL(href,base);
      if(u.hostname==='localhost'||u.hostname==='127.0.0.1'){
        return {port:Number(u.port||PORT),path:(u.pathname||'/')+u.search+u.hash};
      }
      return {external:u.href};
    }catch(e){return null;}
  }
  document.addEventListener('click',function(e){
    var a=e.target&&e.target.closest?e.target.closest('a[href]'):null;
    if(!a) return;
    var href=a.getAttribute('href');
    var dest=toGuest(href);
    if(!dest) return;
    e.preventDefault();
    parent.postMessage({type:'tm-browser-nav',tabId:TAB,dest:dest},'*');
  },true);
  document.addEventListener('submit',function(e){
    var f=e.target;
    if(!f||f.tagName!=='FORM') return;
    var method=(f.getAttribute('method')||'GET').toUpperCase();
    var action=f.getAttribute('action')||CUR;
    var dest=toGuest(action);
    if(!dest||dest.external) return;
    e.preventDefault();
    var fd=new FormData(f);
    var params=new URLSearchParams();
    fd.forEach(function(v,k){params.append(k,String(v));});
    if(method==='GET'){
      var sep=dest.path.indexOf('?')>=0?'&':'?';
      dest.path=dest.path+(params.toString()?sep+params.toString():'');
      parent.postMessage({type:'tm-browser-nav',tabId:TAB,dest:dest},'*');
    }else{
      parent.postMessage({type:'tm-browser-nav',tabId:TAB,dest:dest,method:method,body:params.toString()},'*');
    }
  },true);
  if(document.title){
    parent.postMessage({type:'tm-browser-title',tabId:TAB,title:document.title},'*');
  }
})();
</script>`;
}

/** Fetch a guest HTTP endpoint directly through the VM's TCP stack and render it for a sandboxed iframe. */
export async function fetchGuestPage(
  vm: Machine,
  tabId: string,
  target: GuestUrl,
  opts?: { method?: string; body?: string },
): Promise<RenderedPage> {
  const path = target.path.startsWith("/") ? target.path : `/${target.path}`;
  const reqInit: RequestInit = {
    method: opts?.method ?? "GET",
    signal: AbortSignal.timeout(10_000),
  };
  if (opts?.body !== undefined && reqInit.method !== "GET") {
    reqInit.body = opts.body;
    reqInit.headers = { "Content-Type": "application/x-www-form-urlencoded" };
  }

  let res = await vm.port(target.port).fetch(path, reqInit);
  let finalPath = path;

  // Follow up to 4 local HTTP redirects cleanly
  for (let hop = 0; hop < 4 && res.status >= 300 && res.status < 400; hop++) {
    const loc = res.headers.get("location");
    if (!loc) break;
    const next = resolveRelativePath(finalPath, loc);
    if (!next) break;
    finalPath = next;
    res = await vm.port(target.port).fetch(finalPath, { signal: AbortSignal.timeout(10_000) });
  }

  const ct = (res.headers.get("content-type") ?? "text/plain").toLowerCase();
  const finalUrl: GuestUrl = { port: target.port, path: finalPath };

  if (ct.includes("text/html") || ct.includes("application/xhtml")) {
    let html = await res.text();
    const titleMatch = /<title[^>]*>([\s\S]*?)<\/title>/i.exec(html);
    const title = titleMatch ? titleMatch[1].trim() : `localhost:${target.port}`;

    // Inline local stylesheets (<link rel="stylesheet" href="...">)
    const cssRe = /<link\b[^>]*rel=["']?stylesheet["']?[^>]*href=["']([^"']+)["'][^>]*>/gi;
    const cssMatches = [...html.matchAll(cssRe)];
    for (const m of cssMatches.slice(0, 12)) {
      const rel = resolveRelativePath(finalPath, m[1]);
      if (!rel) continue;
      try {
        const cr = await vm.port(target.port).fetch(rel, { signal: AbortSignal.timeout(4000) });
        if (cr.ok) {
          const cssText = await cr.text();
          html = html.replace(m[0], `<style>${cssText}</style>`);
        }
      } catch {
        // leave tag as-is
      }
    }

    // Inline local images (<img src="...">) as data URIs
    const imgRe = /(<img\b[^>]*\bsrc=["'])([^"']+)(["'])/gi;
    const imgMatches = [...html.matchAll(imgRe)];
    for (const m of imgMatches.slice(0, 16)) {
      const rel = resolveRelativePath(finalPath, m[2]);
      if (!rel) continue;
      const uri = await fetchAsDataUri(vm, target.port, rel, "image/png");
      if (uri) html = html.replace(m[0], `${m[1]}${uri}${m[3]}`);
    }

    // Inline local scripts (<script src="..."></script>)
    const scriptRe = /<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*><\/script>/gi;
    const scriptMatches = [...html.matchAll(scriptRe)];
    for (const m of scriptMatches.slice(0, 12)) {
      const rel = resolveRelativePath(finalPath, m[1]);
      if (!rel) continue;
      try {
        const sr = await vm.port(target.port).fetch(rel, { signal: AbortSignal.timeout(4000) });
        if (sr.ok) {
          const jsText = await sr.text();
          html = html.replace(m[0], `<script>${jsText.replace(/<\/script>/gi, "<\\/script>")}</script>`);
        }
      } catch {
        // skip
      }
    }

    const bridge = buildNavBridgeScript(tabId, target.port, finalPath);
    if (/<\/body>/i.test(html)) html = html.replace(/<\/body>/i, `${bridge}</body>`);
    else html += bridge;

    return { url: finalUrl, title, status: res.status, statusText: res.statusText, contentType: ct, srcdoc: html };
  }

  if (ct.startsWith("image/")) {
    const bytes = new Uint8Array(await res.arrayBuffer());
    const mime = ct.split(";")[0].trim();
    const src = `data:${mime};base64,${uint8ToBase64(bytes)}`;
    const srcdoc = `<!doctype html><body style="margin:0;min-height:100vh;display:grid;place-items:center;background:#111;"><img src="${src}" style="max-width:100%;max-height:100vh;object-fit:contain;" /></body>`;
    return {
      url: finalUrl,
      title: finalPath.split("/").pop() || `localhost:${target.port}`,
      status: res.status,
      statusText: res.statusText,
      contentType: ct,
      srcdoc,
    };
  }

  // JSON or plain text
  const raw = await res.text();
  let formatted = raw;
  if (ct.includes("json")) {
    try {
      formatted = JSON.stringify(JSON.parse(raw), null, 2);
    } catch {
      // keep raw
    }
  }
  const srcdoc = `<!doctype html><html><head><meta charset="utf-8"><style>
    body{margin:0;padding:18px 20px;font:13px/1.55 ui-monospace,SFMono-Regular,Menlo,monospace;background:#fafafa;color:#1d1d1f;white-space:pre-wrap;word-break:break-word;}
    @media(prefers-color-scheme:dark){body{background:#18181b;color:#e4e4e7;}}
  </style></head><body>${escapeHtml(formatted)}</body></html>`;

  return {
    url: finalUrl,
    title: `localhost:${target.port}${finalPath}`,
    status: res.status,
    statusText: res.statusText,
    contentType: ct,
    srcdoc,
  };
}
