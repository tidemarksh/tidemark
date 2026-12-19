# Hosting the site

`cargo xtask dist` builds the VM app, the demos and the portal, and lays out what each host serves in `target/dist`:

| Directory               | What                                                                                      | Host                            |
| ----------------------- | ----------------------------------------------------------------------------------------- | ------------------------------- |
| `pages/web`             | the main web desktop (`tidemark.sh`, instant multi-ISA Linux desktop)                     | a static host (`<domain>`)      |
| `pages/vm`              | the VM app                                                                                | a static host (`vm.<domain>`)   |
| `pages/play`            | the classic demos                                                                         | a static host (`play.<domain>`) |
| `dl/<version>/modules`  | the machines' modules, firmware and kernels                                               | a file server (`dl.<domain>`)   |
| `dl/<version>/prepared` | the demos' prepared machines                                                              | the same file server            |
| `portal`                | the portal's site: a guest's web server in a tab of its own, for every name of the portal | a server for every name         |

With them, a relay ([Running a relay](relay.md)) takes the machines to the internet.

## Building

What the site is made of comes first (the README's build steps): the modules, kernels and firmware, the editor's
workbench (`cargo xtask code-oss`), and the demos' prepared machine (`pnpm image` and `pnpm prepare-demo` in
`apps/play`). Then:

```sh
cargo xtask dist --dl https://dl.example.org/ --relay wss://relay.example.org/ \
  --portal 'https://{name}-portal.example.org/' --pages https://play.example.org,https://vm.example.org
```

Without them, the places are tidemark.sh's (`https://dl.tidemark.sh/`, `wss://relay.tidemark.sh/`,
`https://{name}-portal.tidemark.sh/`, and its pages `https://tidemark.sh`, `https://play.tidemark.sh` and `https://vm.tidemark.sh`).
`--portal` is where the portal's site answers for a portal of a name, `{name}` in its first label (`https://{name}.portal.example.org/`
works as well). `--pages` lists the origins of the pages that may open portals (the portal answers no other page).
The pages take the large files from `<dl>/<version>/`, with `<version>` the SDK's: a prepared machine belongs to the
modules it was made with, so a new version goes beside the old one.

The task checks that no file of the static sites is over 25 MiB and that each has at most 20,000 files.

## The static sites

`pages/vm` and `pages/play` are plain files. Each has a `_headers` file (Cloudflare Pages' and Netlify's form) with
the headers every page needs, because the machine's threads share memory:

```
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
```

`pages/play` also lets the editor's files be read from the portal's origin, where the editor's webviews are:
under `/code-oss/`, `Access-Control-Allow-Origin: *` and `Cross-Origin-Resource-Policy: cross-origin`.

On another host, send these with the responses they are for. With Cloudflare Pages:

```sh
npx wrangler pages deploy target/dist/pages/vm --project-name <vm project>
npx wrangler pages deploy target/dist/pages/play --project-name <play project>
```

## The file server

`dl` holds files of up to 2 GB that the pages read in parts, from another origin. The server must:

- answer range requests (`Range`, `206 Partial Content`);
- allow the sites' origins with CORS: `GET` and `HEAD`, the request header `Range`, and the response headers
  `Content-Range`, `Content-Length` and `Accept-Ranges` exposed;
- send `.wasm` as `application/wasm` and `.mjs` as `text/javascript`, and nothing compressed in transit that the page
  would then receive decompressed (`memory.zst` is read as it is stored).

With Cloudflare R2: a bucket with a custom domain, a CORS rule like

```json
[
  {
    "AllowedOrigins": ["https://vm.example.org", "https://play.example.org"],
    "AllowedMethods": ["GET", "HEAD"],
    "AllowedHeaders": ["Range"],
    "ExposeHeaders": ["Content-Range", "Content-Length", "Accept-Ranges"],
    "MaxAgeSeconds": 86400
  }
]
```

and the files copied with any S3 client, for example `rclone copy target/dist/dl r2:<bucket>`. Check the types of a
module after the copy (`curl -I https://dl.example.org/<version>/modules/gpu/virgl/virgl.mjs`).

## The portal

The portal opens a guest's web server at an address of its own, the name in its first label
(`https://<name>-portal.<domain>/`, as `--portal` says): a site of its own for each, so that a guest's pages share
nothing with the VM app's or with each other. The editor's webviews (Code OSS's previews and its extensions' views)
are on the same server, each at an origin whose first label is a hash: the portal's address with that label replaced
(`https://<hash>.<domain>/__tidemark/webview/` for `https://{name}-portal.<domain>/`).

`target/dist/portal` is laid out as it is served, for every one of those names:

- every path that is not a file is `index.html`;
- `/__tidemark/sw.js` needs the header `Service-Worker-Allowed: /`, and `/__tidemark/webview/` the headers
  `Cross-Origin-Embedder-Policy: require-corp` and `Cross-Origin-Resource-Policy: cross-origin` (the demos' page,
  cross-origin isolated, embeds them). `_headers` says so, in Cloudflare's form.

It needs a certificate for every name: a wildcard. With names in the first label under your domain
(`<name>-portal.<domain>`, `<hash>.<domain>`), Cloudflare's free certificate covers them. A Worker with only static
assets serves them:

```jsonc
// wrangler.jsonc
{
  "name": "portal",
  "compatibility_date": "2026-12-01",
  "assets": { "directory": "target/dist/portal", "not_found_handling": "single-page-application" },
  // (every name under the domain; the hosts that are something else are routes without a Worker)
  "routes": [{ "pattern": "*.example.org/*", "zone_name": "example.org" }],
}
```

with a proxied DNS record for `*.<domain>`. On a server of your own, with names under `portal.<domain>`
(`--portal 'https://{name}.portal.example.org/'`) and a certificate for `*.portal.<domain>` (Let's Encrypt with a DNS
challenge), nginx:

```nginx
server {
    listen 443 ssl;
    server_name *.portal.example.org;
    ssl_certificate     /etc/letsencrypt/live/portal.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/portal.example.org/privkey.pem;
    root /srv/tidemark/portal;

    location = /__tidemark/sw.js {
        add_header Service-Worker-Allowed /;
    }
    location /__tidemark/webview/ {
        add_header Cross-Origin-Embedder-Policy require-corp;
        add_header Cross-Origin-Resource-Policy cross-origin;
    }
    location / {
        try_files $uri /index.html;
    }
}
```

The pages that may open portals are the ones `--pages` names.

## The relay

Run `tm-relay` where it may reach the internet, and let the two sites use it:

```sh
tm-relay --listen 0.0.0.0:443 --tls-cert cert.pem --tls-key key.pem \
  --allow-origin https://vm.example.org --allow-origin https://play.example.org
```
