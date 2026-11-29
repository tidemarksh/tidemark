# The engine

The engine runs a guest's processors: it keeps their state, runs their code and gives the rest of the machine the
few points where it has to see them. It is a library (`crates/engine`); a product builds a machine around it and
never looks inside.

## Its boundary

`crates/engine/api` (`tm-engine-api`) is all a product sees, in the shape of KVM's interface:

- An `Engine` makes guest RAM (`new_ram`) and the processors (`Vcpu`). `Vcpu::run` runs one until it has to stop,
  and says why (`Exit`): it halted, the machine has to answer an access (a device, a port, a system register), it
  was kicked, an instruction is not implemented (`Exit::Unsupported`: an honest stop, never a silent approximation),
  or, for an operating system outside the processor, a system call or an exception (`Exit::Syscall`,
  `Exit::Exception`).
- A processor's state crosses the boundary only as its instruction set's state (`Isa::State`, serialisable), and
  only while it is not running.
- Devices, time and interrupts come from the machine through one handle per processor (`Isa::Machine`), each access
  passed on once and in order.
- A `Kick` (stop, or look at the interrupts) is honoured within a bounded amount of guest execution.
- Nothing here depends on the instruction set: each one says what its state and its machine are by implementing
  `Isa` (`tm-cpu-x86_64`, `tm-cpu-aarch64`).

## Guest memory

`crates/engine/memory` (`tm-memory`): guest RAM, and the one port through which everything outside the engine
touches it (`PhysMem`). Devices' DMA, the page-table walker and the boot code read and write through the port, and
every write through it is reported to the engine (`WriteObserver`): that is how the engine learns that code it
translated may have changed.

In the browser the bytes are a wasm memory of their own (the guest's memory: 64-bit when the guest has more than
4 GiB), shared by every thread of the machine. Rust cannot point into another memory, so the port reaches it through
a few functions on it. Natively (`tm-run`, the tests) it is a buffer of the process. The bytes are shared without
locks, as real RAM is: two guest processors racing on a location is the guest's business. 16-byte
compare-and-swaps (Arm's 128-bit store exclusive, x86's CMPXCHG16B) take a lock chosen by the address, since wasm
has no 16-byte atomics.

## Two engines

- **The reference** (`InterpEngine`, `core/src/interp.rs`): decodes and runs one instruction at a time through the
  instruction set's semantics. It is the definition the other engine is compared with (`tests/native.rs`), and
  what runs an instruction the translation does not handle.
- **The translating engine** (`TranslatingEngine`, `core/src/dispatch.rs`): what the products run. The rest of
  this file is about it.

## The translating engine

### From interpreted to translated

Each processor runs its code first with the instruction set's **block interpreter**: basic blocks decoded once and
kept, run from the decoded form. The dispatcher counts arrivals at the places code is entered (`HOT` = 64 arrivals
of a call target make it hot). A hot place is the entry of a **unit**: a function of the guest, found by following
its branches from the entry (jump tables included), with the places learned since (the targets of its indirect
jumps, the heads of hot loops). The unit is translated into one wasm function.

A **slot** names a unit, one per key (the physical address of its entry and the privilege level), up to 262,080.
Translated code calls another unit through its slot (an index into the function table), so a slot is not given
back today; the engine's minute line in the log says how many are taken.

### Translating, shared between processors

Units are translated on a thread of their own that translates for every processor; several units go into one
module. What a unit was translated from is kept as a **recipe** (its entries, the pages and bytes it was made from,
the module): another processor that wants the same unit takes the recipe when the same code is mapped there, and
the module is compiled once for all.

### The store and compiling ahead

A module's bytes go into the **store**, memory outside the engine's that every thread reads. Threads of the page
(`packages/engine`, four of them) **compile modules ahead** of the processors and send the compiled module to every
processor's thread, so a processor rarely waits for the browser's compiler. A module's **mark** is a word in the
engine's memory holding its generation and how many processor threads hold it compiled: once every one does, its
bytes in the store are not needed and their room is freed; once the module is gone, the mark's generation moves on
and nobody installs it again.

### Running translated code

Each processor has a **block** in the engine's memory: its context (the instruction set's registers, and the
words translated code and the dispatcher share: why a unit left, requests for attention, the instruction to leave
to the reference, ...), two tables of remembered page translations (user, kernel: 262,144 entries each), two tables
of recent call targets, and a cell per slot (the epoch it was verified in, whether it ran).

Translated code reads and writes guest memory through the remembered translations: a hit is an inline check and a
load or store at the page's place in the guest's memory; a miss calls the runtime, which walks the page tables. A
unit runs only if it was verified in the current mapping epoch (the pages it was made from are still mapped where
it was made); a write to the page tables' base moves the epoch (kernel units on global pages keep theirs).

A unit leaves for the dispatcher with a reason (`layout::why`): it returned, its function jumped somewhere it has
no code for, an interrupt or a stop was asked for, an exception was raised, code was written. Where it goes on is
often a known entry: the dispatcher's **short path** enters it without rebuilding the processor's state.

### Code that changes

The pages translated code was made from are marked. A write to one, by translated code, the reference or a device
through `PhysMem`, kills the units made from it on every processor; a store that would change code the processor is
running is not made in translated code but left to the reference, which writes and has the units dropped.

### Dropping what is not used

A module none of whose units ran for 60 s is dropped (`IDLE_NS`): its recipes go, and each processor kills its units
of it, so the browser can collect the module's bytes and machine code. Code that runs again is translated again.

## The engine as a wasm module

`crates/engine/wasm` builds the engine as one wasm module per instruction set (`engine.wasm`, and `engine-64.wasm`
for a 64-bit guest memory). A product's module (the machine, `crates/system/wasm`; the light machines' kernel)
drives it through its `tm_engine_*` and `tm_vcpu_*` exports, on the same guest memory; questions to the machine go
through functions the page puts into the engine's table, and what does not fit a call's numbers through a shared
place at the end of the guest's memory (`tm_engine_api::shared`).

Every thread of a machine has an instance on the engine's memory: a processor's thread runs its processor, the
translating thread runs `tm_translate`, and any thread that tells the engine something (a kick, a device's write)
calls it. `packages/engine` is the page's side: it compiles translated code, installs it in each thread's function
table, runs the threads that compile ahead and gives the engine its `host_*` imports.

## An operating system outside the processors

For light machines the operating system is not run by the processors: a Linux kernel built for wasm calls the
engine to run a program, and the engine returns at the program's system call or exception, as a kernel's entry
would be reached on hardware. The kernel tells the engine, when it makes a processor, where each of its tasks'
registers are and the values of the control registers; the engine reads and writes the registers there in place.
Nothing in the engine knows it is Linux.
