#!/bin/sh
# The demos' disk image (image/Dockerfile) into public/images/. Code OSS's server first: `cargo xtask code-oss` makes
# public/code-oss-server-linux-x64.tar.gz. nginx's image for x86-64 (alpine) is saved from this computer's Docker into
# the build, and loaded into the guest's Docker on its first boot.
set -eu
here=$(dirname "$0")
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
cp "$here/Dockerfile" "$context/"
cp -r "$here/tutorial" "$context/"
cp --reflink=auto "$here/../public/code-oss-server-linux-x64.tar.gz" "$context/"
docker pull --platform linux/amd64 nginx:alpine
docker save --platform linux/amd64 nginx:alpine -o "$context/nginx-alpine.tar"
docker build --output "type=local,dest=$here/../public/images" "$context"
