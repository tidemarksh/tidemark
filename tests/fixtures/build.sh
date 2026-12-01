#!/bin/sh
# build.sh <x86_64|aarch64|riscv64>: rebuild <arch>/fns.bin and <arch>/fns.syms from fns.c. Only to change the fixture: the
# golden hashes in golden.rs are pinned to these bytes (another compiler makes other bytes; record the hashes anew).
set -e
cd "$(dirname "$0")"
case "$1" in
x86_64) target=x86_64-linux-gnu ;;
aarch64) target=aarch64-linux-gnu ;;
riscv64) target=riscv64-linux-gnu ;;
*) echo "build.sh x86_64|aarch64|riscv64" >&2; exit 2 ;;
esac
LLD=$(find -L "$(rustc --print sysroot)" -name rust-lld -type f | head -1)
tmp=$(mktemp -d)
# (Nix's compiler wrapper adds hardening flags for the host, some of which other targets do not have)
export NIX_HARDENING_ENABLE=""
clang --target=$target -O2 -fPIC -fno-stack-protector -ffreestanding -c -o $tmp/fns.o fns.c
$LLD -flavor gnu -static -e 0 -z max-page-size=4096 --image-base=0x400000 -o $tmp/fns.elf $tmp/fns.o
mkdir -p $1
llvm-objcopy -O binary $tmp/fns.elf $1/fns.bin
# the image's first address (its lowest section's), then each function's name, address and size
llvm-objdump -h $tmp/fns.elf | awk '$3 ~ /^0/ && $4 ~ /^0/ && $4 != "0000000000000000" {print $4}' | sort | head -1 | sed 's/^/IMAGE /' > $1/fns.syms
llvm-nm --print-size --defined-only $tmp/fns.elf | awk '$3 == "T" {print $4, $1, $2}' | sort >> $1/fns.syms
rm -r $tmp
