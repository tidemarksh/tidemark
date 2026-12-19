#!/bin/bash
# Run by `cargo xtask code-oss` in a container of the guest's distribution (build.toml's `natives_on`): Code OSS's
# server's native modules (node-pty, the file watcher, sqlite, ...) built again against its libraries, for the Node.js
# the server runs on ($NODE_VERSION), and copied to /out by their place under node_modules. (Built on the build host,
# they need its newer glibc.)
#   /src: the Code OSS checkout (read only); /out: where the modules go; $OWNER: who /out's files belong to.
set -euo pipefail
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq build-essential python3 libkrb5-dev curl xz-utils ca-certificates > /dev/null
NODE_ARCH="${NODE_ARCH:-x64}"
curl -fsSL "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-$NODE_ARCH.tar.xz" | tar -xJ -C /opt
export PATH="/opt/node-v$NODE_VERSION-linux-$NODE_ARCH/bin:$PATH"
# (the server's dependencies are remote/'s; its pnpmfile reads the build scripts beside it)
mkdir -p /build
cp -a /src/remote /build/remote
cp -a /src/build /build/build
cd /build/remote
npx -y "pnpm@$PNPM_VERSION" rebuild > /out/rebuild.log 2>&1 || { tail -20 /out/rebuild.log; exit 1; }
cd /build/remote/node_modules
find -L . -path ./.pnpm -prune -o -name "*.node" -path "*/build/Release/*" -not -path "*/obj.target/*" -print |
  while read -r f; do
    mkdir -p "/out/$(dirname "$f")"
    cp -L "$f" "/out/$f"
  done
chown -R "$OWNER" /out
