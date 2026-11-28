# SPDX-License-Identifier: GPL-2.0-only
extra-y := vmlinux.lds
obj-y := console.o cpu.o engine.o entry.o irq.o msi.o park.o process.o setup.o smp.o time.o
# (Linux's hypervisor console's own header)
CFLAGS_console.o := -I$(srctree)/drivers/tty/hvc
