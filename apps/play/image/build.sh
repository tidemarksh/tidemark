#!/bin/sh
# The editor's disk image (image/Dockerfile) into public/images/. Code OSS's server first: `cargo xtask code-oss`
# makes public/code-oss-server-linux-x64.tar.gz.
set -eu
here=$(dirname "$0")
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
cp "$here/Dockerfile" "$context/"
cp --reflink=auto "$here/../public/code-oss-server-linux-x64.tar.gz" "$context/"
docker build --output "type=local,dest=$here/../public/images" "$context"
