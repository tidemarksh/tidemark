# Hosting the site

`cargo xtask dist` builds the VM app, the demos and the portal, and lays out what each host serves in `target/dist`:

| Directory               | What                                                                                            | Host                            |
| ----------------------- | ----------------------------------------------------------------------------------------------- | ------------------------------- |
| `pages/vm`              | the VM app                                                                                      | a static host (`vm.<domain>`)   |
| `pages/play`            | the demos and their entry page                                                                  | a static host (`play.<domain>`) |
| `dl/<version>/modules`  | the machines' modules, firmware and kernels                                                     | a file server (`dl.<domain>`)   |
| `dl/<version>/prepared` | the demos' prepared machines                                                                    | the same file server            |
| `portal`                | the portal's site: a guest's web server in a tab of its own, for every `<name>.portal.<domain>` | a server of your own            |

With them, a relay ([Running a relay](relay.md)) takes the machines to the internet.

## Building

What the site is made of comes first (the README's build steps): the modules, kernels and firmware, the editor's
workbench (`cargo xtask code-oss`), and the demos' prepared machine (`pnpm image` and `pnpm prepare-demo` in
`apps/play`). Then:

```sh
cargo xtask dist --dl https://dl.example.org/ --relay wss://relay.example.org/ \
  --portal https://portal.example.org/ --pages https://play.example.org,https://vm.example.org
```

Without them, the places are tidemark.sh's (`https://dl.tidemark.sh/`, `wss://relay.tidemark.sh/`,
`https://portal.tidemark.sh/`, and its pages `https://play.tidemark.sh` and `https://vm.tidemark.sh`). `--portal` is
the portal's site: a portal opens at `<name>.` and its host. `--pages` lists the origins of the pages that may open
portals (the portal answers no other page).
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

The portal opens a guest's web server at `https://<name>-<port>.portal.<domain>/`: a site of its own for each, so
that a guest's pages share nothing with the VM app's or with each other. It needs a wildcard certificate
(`*.portal.<domain>`, for example from Let's Encrypt with a DNS challenge) and a server that answers:

- `/__tidemark/sw.js` with the built `sw.js` and the header `Service-Worker-Allowed: /`;
- `/__tidemark/webview/` with the editor's webviews (Code OSS's previews and its extensions' views, each on an origin of
  its own under the same wildcard name), with the headers `Cross-Origin-Embedder-Policy: require-corp` and
  `Cross-Origin-Resource-Policy: cross-origin`, as the demos' page embeds them;
- every other path under `/__tidemark/` with the built file of that name;
- every path not under `/__tidemark/` with `index.html`.

With nginx:

```nginx
server {
    listen 443 ssl;
    server_name *.portal.example.org;
    ssl_certificate     /etc/letsencrypt/live/portal.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/portal.example.org/privkey.pem;
    root /srv/tidemark/portal;

    location = /__tidemark/sw.js {
        add_header Service-Worker-Allowed /;
        try_files /sw.js =404;
    }
    location /__tidemark/webview/ {
        add_header Cross-Origin-Embedder-Policy require-corp;
        add_header Cross-Origin-Resource-Policy cross-origin;
        rewrite ^/__tidemark/(.*)$ /$1 break;
    }
    location /__tidemark/ {
        rewrite ^/__tidemark/(.*)$ /$1 break;
    }
    location / {
        try_files /index.html =404;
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
