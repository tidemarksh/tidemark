#!/bin/sh
# The Docker demo's disk image (image/docker.Dockerfile) into public/images/: nginx's image for x86-64 (alpine) saved
# from this computer's Docker into the build, loaded into the guest's Docker on its first boot.
set -eu
here=$(dirname "$0")
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
cp "$here/docker.Dockerfile" "$context/Dockerfile"
docker pull --platform linux/amd64 nginx:alpine
docker save --platform linux/amd64 nginx:alpine -o "$context/nginx-alpine.tar"
docker build --output "type=local,dest=$here/../public/images" "$context"
