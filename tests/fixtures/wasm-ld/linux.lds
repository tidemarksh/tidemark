/* The shape of Linux's vmlinux.lds (include/asm-generic/vmlinux.lds.h) after the preprocessor, for a kernel whose
 * code is not in linear memory. */
OUTPUT_ARCH(wasm)
ENTRY(start_kernel)
jiffies = jiffies_64;
SECTIONS
{
 . = 4096;
 _stext = .;
 .text : AT(ADDR(.text) - 0) { *(.text .text.*) }
 _etext = .;
 . = ALIGN((1 << 12));
 .rodata : AT(ADDR(.rodata) - 0) { __start_rodata = .; *(.rodata) *(.rodata.[0-9a-zA-Z_]*) *(.rodata..L*) }
 __ksymtab : AT(ADDR(__ksymtab) - 0) { __start___ksymtab = .; KEEP(*(SORT(___ksymtab+*))) __stop___ksymtab = .; }
 __param : AT(ADDR(__param) - 0) { __start___param = .; KEEP(*(__param)) __stop___param = .; }
 . = ALIGN((1 << 12)); __end_rodata = .;
 _sdata = .;
 .data : AT(ADDR(.data) - 0) { *(.data .data.[0-9a-zA-Z_]*) CONSTRUCTORS }
 _edata = .;
 .init.data : AT(ADDR(.init.data) - 0) {
  . = ALIGN(8); __initcall_start = .;
  __initcall1_start = .; KEEP(*(.initcall1.init)) KEEP(*(.initcall1s.init))
  __initcall6_start = .; KEEP(*(.initcall6.init)) KEEP(*(.initcall6s.init))
  __initcall_end = .;
 }
 . = ALIGN((1 << 12));
 .data..percpu : AT(ADDR(.data..percpu) - 0) {
  __per_cpu_load = .; __per_cpu_start = .;
  *(.data..percpu..first) . = ALIGN((1 << 12));
  *(SORT_BY_ALIGNMENT(.data..percpu..hot.*))
  *(.data..percpu)
  __per_cpu_end = .;
 }
 . = ALIGN((1 << 12));
 __bss_start = .;
 .bss : AT(ADDR(.bss) - 0) { *(.bss..page_aligned) *(.bss .bss.[0-9a-zA-Z_]*) *(COMMON) }
 . = ALIGN(8); __bss_stop = .;
 _end = .;
 .comment 0 : { *(.comment) }
 .debug_info 0 : { *(.debug_info) }
 /DISCARD/ : { *(.exit.data .exit.data.*) *(.discard) *(.discard.*) }
 ASSERT(SIZEOF(.data..percpu) > 0, "no per-CPU data")
}
ASSERT(_end > _sdata, "the data ends before it starts")
