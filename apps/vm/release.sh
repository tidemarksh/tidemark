#!/bin/sh
# The release of the VM app and the modules the SDK reads, from the repository's root, after the modules, kernels and
# firmware are built (cargo xtask wasm, wasm user, linux x86_64, linux aarch64, firmware) and wrangler is logged in:
#
# 1. apps/vm/public (the kinds' modules, firmware, kernels, the 3D renderers) to R2, at
#    assets.tidemark.sh/v<version>/, the version the SDK's package.json says. A version's are never written again,
#    so they are cached for good.
# 2. The VM app, built to read them there, to Cloudflare Pages (vm.tidemark.sh).
#
# The tag v<version> then publishes the SDK (.github/workflows/npm.yml), which reads the same modules.
#
# Once, before the first release:
#   wrangler r2 bucket create tidemark-assets
#   wrangler r2 bucket domain add tidemark-assets --domain assets.tidemark.sh --zone-id <tidemark.sh's zone id>
#   wrangler r2 bucket cors set tidemark-assets --file apps/vm/assets-cors.json
#   wrangler pages project create tidemark-vm --production-branch main (and its domain vm.tidemark.sh, in the dashboard)
set -eu
wrangler() { npx --yes wrangler@4 "$@"; }

version=v$(node -p 'require("./packages/sdk/package.json").version')
assets=https://assets.tidemark.sh/$version/
if curl -fsSI "${assets}machines.json" >/dev/null; then
  echo "$assets holds the modules of $version already: a version's are not written again" >&2
  exit 1
fi

# machines.json last: the SDK's release waits for it (a version's other files are there before it)
(
  cd apps/vm/public
  find . -type f ! -path ./machines.json | sed 's|^\./||'
  echo machines.json
) | while read -r file; do
  case $file in
    *.wasm) type=application/wasm ;;
    *.json) type=application/json ;;
    *.mjs) type=text/javascript ;;
    *.md | *.txt | *-GPL | *-Clause) type=text/plain ;;
    *) type=application/octet-stream ;;
  esac
  wrangler r2 object put "tidemark-assets/$version/$file" --remote --file "apps/vm/public/$file" \
    --content-type "$type" --cache-control "public, max-age=31536000, immutable"
done

# the app: its own files only, cross-origin isolated (its workers share memory)
VITE_TIDEMARK_ASSETS=$assets pnpm --filter @tidemarksh/vm build
printf '/*\n  Cross-Origin-Opener-Policy: same-origin\n  Cross-Origin-Embedder-Policy: require-corp\n' > target/vm/_headers
wrangler pages deploy target/vm --project-name tidemark-vm --branch main
