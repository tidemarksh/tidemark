# SPDX-License-Identifier: GPL-2.0-only
#
# Built with clang and wasm-ld (LLVM=1 CROSS_COMPILE=wasm64-unknown-unknown-
# LD=wasm-ld): the kernel is a wasm64 module on an imported shared memory, the
# guest's memory. wasm-ld places the kernel's data with vmlinux.lds (a wasm-ld
# that reads linker scripts: the Tidemark project's third_party/llvm).

KBUILD_DEFCONFIG := x86_64_defconfig
UTS_MACHINE := $(CONFIG_WASM_USER_ISA)

# the wasm features every browser the kernel runs in has
wasm-features := -matomics -mbulk-memory -mmutable-globals -msign-ext \
		 -mnontrapping-fptoint -mmultivalue -mreference-types

KBUILD_CFLAGS += $(wasm-features) -fno-builtin
# wasm code has no addresses, so no caller has one: the callers Linux records
# for debugging are 0 (the places _THIS_IP_ names: asm/linkage.h)
KBUILD_CFLAGS += '-D__builtin_return_address(n)=((void*)0)'
KBUILD_AFLAGS += $(wasm-features)

KBUILD_LDFLAGS += -mwasm64 --error-limit=0
# the module (not the objects linked on the way to it, -r): on the guest's
# memory, shared by every CPU's instance
LDFLAGS_vmlinux += --shared-memory --import-memory --no-entry \
		   --max-memory=17179869184

# The user programs' instruction set: its page tables and its user ABI
# (arch/wasm-abi/<isa>), and the headers its programs see, its own Linux's
# (arch/<arch>/include/uapi; what that lacks is the generic one, in
# arch/wasm-abi/<isa>/include/uapi). arch/wasm/include/uapi/asm passes each
# header on to them (#include_next).
export WASM_USER_ISA := $(CONFIG_WASM_USER_ISA)
wasm-abi := arch/wasm-abi/$(WASM_USER_ISA)
wasm-uapi-arch-x86_64 := x86
wasm-uapi-arch-aarch64 := arm64
wasm-uapi-arch-riscv64 := riscv
KBUILD_CPPFLAGS += -I$(srctree)/$(wasm-abi)/include \
		   -I$(srctree)/$(wasm-abi)/include/uapi \
		   -I$(srctree)/arch/$(wasm-uapi-arch-$(WASM_USER_ISA))/include/uapi
# What Linux's common headers decide by the compiler's instruction set
# (__x86_64__, which the kernel's, wasm, is not): x86-64's epoll_event is
# packed (include/uapi/linux/eventpoll.h).
wasm-cppflags-x86_64 := '-DEPOLL_PACKED=__attribute__((packed))'
KBUILD_CPPFLAGS += $(wasm-cppflags-$(WASM_USER_ISA))
core-y += $(wasm-abi)/
libs-y += arch/wasm/lib/

all: vmlinux

define archhelp
  echo  '* vmlinux         - the kernel, a wasm module'
endef
