# The engine

The engine runs the guest's processors. It is a library (`crates/engine`); products build machines around it
without looking inside.

## Interface

`crates/engine/api` follows KVM's shape:

- `Engine` creates guest RAM (`new_ram`) and processors (`Vcpu`).
- `Vcpu::run` runs a processor until it must stop and returns an `Exit`: halted, a device or register access for
  the machine, a kick, an unsupported instruction, or (for an OS outside the processor) a system call or exception.
- Processor state crosses the interface only as `Isa::State`, and only while the processor is stopped.
- Devices, time and interrupts come from the machine through `Isa::Machine`, one per processor.
- A `Kick` is honoured within a bounded amount of guest execution.

Each instruction set implements `Isa` (`tm-cpu-x86_64`, `tm-cpu-aarch64`).

## Guest memory

`crates/engine/memory`. Everything outside the engine (device DMA, the page-table walker, boot code) accesses guest
RAM through `PhysMem`, which reports every write to the engine. That's how the engine learns that translated code
may have changed.

In the browser, guest RAM is its own shared wasm memory (64-bit above 4 GiB). Processors share it without locks.
16-byte compare-and-swap takes a lock picked by address, since wasm has no 16-byte atomics.

## Two engines

- `InterpEngine` runs one instruction at a time through the instruction set's semantics. It's the reference that
  translated code is tested against.
- `TranslatingEngine` (`core/src/dispatch.rs`) is what products use. The rest of this page describes it.

## Translation

Code runs first in the instruction set's block interpreter. The dispatcher counts entries; after 64 calls, a
function becomes a **unit**: the code reachable from its entry, plus places learned later (indirect jump targets,
hot loop heads). A unit becomes one wasm function.

Each unit has a **slot**, keyed by the physical address of its entry and the privilege level. Translated code calls
other units through their slots. There are 262,080 slots, and they are not reused yet; the engine logs how many are
taken every minute.

One thread translates for all processors and puts several units in each module. A **recipe** records what a unit
was built from, so another processor with the same code mapped reuses the module instead of translating again.

## Compiling ahead

Module bytes go into the **store**, a buffer every thread can read. Four page threads (`packages/engine`) compile
modules ahead and send them to every processor thread, so processors rarely wait for the browser's compiler.

Each module has a **mark**, a word holding its generation and how many processor threads hold it compiled. Once all
do, its bytes are freed from the store. When the module is dropped, the generation changes so nobody installs it
again.

## Running translated code

Each processor has a **block** in engine memory: its registers, words shared with translated code (why a unit
left, attention requests), two tables of page translations (user and kernel, 262,144 entries each), call-target
tables, and one cell per slot.

Memory accesses check the page translation table inline and call the runtime on a miss. A unit runs only if its
pages are still mapped as when it was verified; a write to the page table base starts a new epoch.

When a unit leaves, it records why. If execution continues at a known entry, the dispatcher's short path enters it
without rebuilding the processor state.

## Changed code and unused code

Pages that translated code came from are marked. A write to one kills the units made from it on every processor.

A module whose units haven't run for 60 seconds is dropped, so the browser can free its memory. Code that runs
again is translated again.

## In the browser

`crates/engine/wasm` builds one module per instruction set (`engine.wasm`, `engine-64.wasm` for 64-bit guest
memory). A product's module drives it through `tm_engine_*` and `tm_vcpu_*` exports on the same guest memory. Every
machine thread has its own instance. `packages/engine` compiles and installs translated code and runs the compile
threads.

## An OS outside the processors

For light machines, the processors don't run the kernel. The kernel, compiled to wasm, asks the engine to run a
program, and the engine returns at the program's next system call or exception. The kernel tells the engine where
each task's registers are, and the engine uses them in place. The engine doesn't know the kernel is Linux.
