#!/bin/sh
# Rebuild x86fns.bin and x86fns.syms from x86fns.c (only to change the fixture: its bytes are pinned by the golden
# hashes in tests/golden.rs).
set -e
LLD=$(find ~/.rustup/toolchains -name rust-lld -type f | head -1)
clang --target=x86_64-linux-gnu -O2 -fPIC -fno-stack-protector -ffreestanding -c -o /tmp/x86fns.o x86fns.c
$LLD -flavor gnu -static -e 0 --image-base=0x400000 -o /tmp/x86fns.elf /tmp/x86fns.o
llvm-objcopy -O binary /tmp/x86fns.elf x86fns.bin
# the image's first address, then each function's address and size
# the image's first address (its lowest section's), then each function's name, address and size
llvm-objdump -h /tmp/x86fns.elf | awk '$3 ~ /^0/ && $4 ~ /^0/ && $4 != "0000000000000000" {print $4}' | sort | head -1 | sed 's/^/IMAGE /' > x86fns.syms
llvm-nm --print-size --defined-only /tmp/x86fns.elf | awk '$3 == "T" {print $4, $1, $2}' | sort >> x86fns.syms
