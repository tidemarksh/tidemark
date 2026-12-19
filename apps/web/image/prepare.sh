#!/bin/sh
# Boot apps/web's Debian image on a light machine, complete first-boot setup, stop heavy on-demand services,
# drop page caches for a minimal memory.zst, and suspend into public/prepared/web-<arch>/.
# Usage: sh image/prepare.sh [x86_64|aarch64|riscv64]
set -eu

arch="${1:-x86_64}"
case "$arch" in
  x86_64|aarch64|riscv64) ;;
  *) echo "usage: $0 [x86_64|aarch64|riscv64]" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
image="$here/../public/images/debian-13-web-${arch}.qcow2"
out="$here/../public/prepared/web-${arch}"

if [ ! -f "$image" ]; then
  echo "missing $image (run: pnpm image:${arch})" >&2
  exit 1
fi

# Ready script:
#  1. Wait for tidemark-agentd on :7681 and autologin bash on hvc0.
#  2. Wait for preloaded nginx:alpine image import (images.service) if tarball was present.
#  3. Stop docker.service & containerd.service (leaving docker.socket listening for on-demand activation!).
#  4. Drop page caches and zero-scrub free physical RAM pages so vm.suspend() skips them
#     and memory.zst stays ultra-compact.
#  5. Warm ONLY the minimal hot pages touched in the first second of resume (tidemark-agentd
#     /api/ping, /api/stats, /api/fs/list and dev shell) so cold browser visits avoid dozens of
#     serial HTTP Range fetches against disk.qcow2.
ready='
  curl -fsS -o /dev/null http://127.0.0.1:7681/api/ping &&
  pgrep -u dev -x bash >/dev/null &&
  [ ! -f /opt/images/nginx-alpine.tar ] &&
  { systemctl stop docker.service containerd.service code-oss.service >/dev/null 2>&1 || true; } &&
  sync &&
  echo 3 > /proc/sys/vm/drop_caches &&
  python3 -c "
import mmap
avail = 0
with open(\"/proc/meminfo\") as f:
    for line in f:
        if line.startswith(\"MemAvailable:\"):
            avail = int(line.split()[1]) * 1024
scrub = max(0, avail - 96 * 1024 * 1024)
if scrub > 0:
    m = mmap.mmap(-1, scrub)
    for off in range(0, scrub, 4096):
        m[off] = 1
        m[off] = 0
    m.close()
" &&
  curl -fsS -o /dev/null http://127.0.0.1:7681/api/ping &&
  curl -fsS -o /dev/null http://127.0.0.1:7681/api/stats &&
  curl -fsS -o /dev/null "http://127.0.0.1:7681/api/fs/list?path=/home/dev" &&
  su - dev -c "ls /home/dev >/dev/null"
'

if ! command -v qemu-img >/dev/null 2>&1; then
  for p in /nix/store/*-qemu-utils-*/bin /nix/store/*-qemu-*/bin; do
    if [ -x "$p/qemu-img" ]; then
      PATH="$p:$PATH"
      export PATH
      break
    fi
  done
fi

node --import "$root/tests/user/ts-loader.mjs" \
  "$root/packages/sdk/src/node/cli.ts" \
  prepare \
  --arch "$arch" \
  --cpus 4 \
  --mem 2048 \
  --disk 16 \
  --image "$image" \
  --ready "$ready" \
  --out "$out"

# Content-address snapshot payloads so CDN/browser caches can hold them as `immutable`
# without ever mixing an old memory.zst/disk.qcow2 with a newer state/machine.json.
rev=$(sha256sum "$out/state" "$out/memory.zst" | sha256sum | cut -c1-12)
mv "$out/disk.qcow2" "$out/disk.${rev}.qcow2"
mv "$out/memory.zst" "$out/memory.${rev}.zst"
mv "$out/state" "$out/state.${rev}"
node -e '
const fs = require("node:fs");
const [p, rev] = process.argv.slice(1);
const m = JSON.parse(fs.readFileSync(p, "utf8"));
m.disk.file = `disk.${rev}.qcow2`;
m.memory = `memory.${rev}.zst`;
m.state = `state.${rev}`;
fs.writeFileSync(p, JSON.stringify(m, null, 2) + "\n");
' "$out/machine.json" "$rev"
echo "prepared web-${arch} (rev ${rev})"
