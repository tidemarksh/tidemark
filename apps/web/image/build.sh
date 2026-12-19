#!/bin/sh
# Build the multi-arch fast-boot Debian 13 disk image for apps/web into public/images/.
# Usage: sh image/build.sh [x86_64|aarch64|riscv64]
set -eu

arch="${1:-x86_64}"
case "$arch" in
  x86_64)  platform="linux/amd64"; with_code_oss=1; code_oss_arch="x64" ;;
  aarch64) platform="linux/arm64"; with_code_oss=1; code_oss_arch="arm64" ;;
  riscv64) platform="linux/riscv64"; with_code_oss=0; code_oss_arch="" ;;
  *) echo "usage: $0 [x86_64|aarch64|riscv64]" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
out_name="debian-13-web-${arch}.qcow2"
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT

mkdir -p "$context/optional" "$here/../public/images"
cp "$here/Dockerfile" "$here/tidemark-agentd.c" "$context/"
cp -r "$root/apps/play/image/tutorial" "$context/tutorial"

if [ "$with_code_oss" = "1" ]; then
  tarball="$root/apps/play/public/code-oss-server-linux-${code_oss_arch}.tar.gz"
  if [ -f "$tarball" ]; then
    cp --reflink=auto "$tarball" "$context/optional/code-oss-server.tar.gz"
  else
    echo "note: $tarball not found; building without Code OSS server (run cargo xtask code-oss ${code_oss_arch} first)" >&2
    with_code_oss=0
  fi
fi

# Preload nginx:alpine when available for this platform
if docker pull --platform "$platform" nginx:alpine >/dev/null 2>&1; then
  docker save --platform "$platform" nginx:alpine -o "$context/optional/nginx-alpine.tar"
else
  echo "note: nginx:alpine unavailable for $platform; skipping preloaded container image" >&2
fi

docker build \
  --platform "$platform" \
  --build-arg "WITH_CODE_OSS=$with_code_oss" \
  --build-arg "OUTPUT_NAME=$out_name" \
  --output "type=local,dest=$here/../public/images" \
  "$context"

echo "built $here/../public/images/$out_name"
