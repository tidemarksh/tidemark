//! The engine as one wasm module for the browser, for one instruction set: the crate built with its feature
//! (`x86_64`, `aarch64`; `cargo xtask wasm` writes `packages/webui/public/engine/<instruction set>/engine.wasm`, and
//! `engine-64.wasm` for a 64-bit guest memory). A product's module (the machine: `crates/system/wasm`) drives it
//! through the `tm_engine_*` and `tm_vcpu_*` exports, on the same guest memory; the page (`packages/engine`)
//! compiles its translated code and gives it the `host_*` imports.
//!
//! Every thread of the machine has an instance on the engine's memory: a processor's thread runs its vCPU, the thread
//! that translates runs `tm_translate`, and every thread that tells the engine something (a kick, a write of a
//! device) calls it. The engine asks the machine its questions through the product's functions the page put into
//! its table ([`machine`]), and what does not fit a call's numbers goes through the shared place of the guest's
//! memory (`tm_engine_api::shared`).
#![cfg(target_family = "wasm")]

mod code;
mod machine;

use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};

use tm_engine::translator::Translator;
use tm_engine_api::{
    Engine as _, Exit, Kick, KickReason, MapChange, PhysMem, Region, Vcpu as _, VcpuId, shared,
};
use tm_memory::guest;

#[cfg(all(feature = "x86_64", not(feature = "aarch64")))]
type TranslatingEngine = tm_cpu_x86_64::engine::TranslatingEngine<tm_cpu_x86_64::engine::X86>;
#[cfg(all(feature = "aarch64", not(feature = "x86_64")))]
type TranslatingEngine = tm_engine::dispatch::TranslatingEngine<tm_cpu_aarch64::engine::Arm>;
#[cfg(not(any(feature = "x86_64", feature = "aarch64")))]
compile_error!("build with one instruction set's feature");
#[cfg(all(feature = "x86_64", feature = "aarch64"))]
compile_error!("build with one instruction set's feature, not two");

type Vcpu = <TranslatingEngine as tm_engine_api::Engine>::Vcpu;
type State = <<TranslatingEngine as tm_engine_api::Engine>::Isa as tm_engine_api::Isa>::State;

/// Where the store of guest memory starts in the guest's memory: at its start (a machine of 4 GiB of guest memory
/// fits a 32-bit memory).
const STORE_AT: u64 = 0;

struct Made {
    engine: TranslatingEngine,
    mem: PhysMem,
    /// where the shared place is in the guest's memory
    shared_at: u64,
    /// each processor's kicker, once its vCPU is made
    kicks: Mutex<Vec<Option<Arc<dyn Kick>>>>,
}

static MADE: OnceLock<Made> = OnceLock::new();
/// The regions of the guest-physical map, before the engine is made (`tm_engine_region`).
static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

thread_local! {
    /// The vCPU this thread runs, and its number.
    static VCPU: RefCell<Option<(u32, Vcpu)>> = const { RefCell::new(None) };
}

fn made() -> &'static Made {
    MADE.get().expect("tm_engine_make has not run")
}

/// Where processor `k`'s bytes of the shared place are in the guest's memory.
pub(crate) fn shared_of(k: u32) -> u64 {
    made().shared_at + k as u64 * shared::BYTES
}

/// A region of the guest-physical map (in order, before `tm_engine_make`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_region(guest: u64, len: u64, offset: u64) {
    REGIONS.lock().unwrap().push(Region { guest, len, offset });
}

/// Make the engine for `cpus` processors and a store of `backing` bytes in the guest's memory (with the regions given
/// before): the guest's memory is grown to hold the store and the shared place after it. Returns where the shared
/// place is.
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_make(cpus: u32, backing: u64) -> u64 {
    let shared_at = (STORE_AT + backing).next_multiple_of(shared::BYTES);
    let engine = TranslatingEngine::make(
        Box::new(move |ram| {
            let arena = fresh(code::ARENA);
            // the store and the shared place in the guest's memory, grown to hold them (the page made it with one
            // page; new pages are zero)
            let end = shared_at.max(STORE_AT + ram) + shared::bytes(cpus as usize);
            let want = end.div_ceil(1 << 16);
            let have = guest::tm_guest_pages();
            if want > have {
                assert_ne!(
                    guest::tm_guest_grow(want - have),
                    u64::MAX,
                    "the guest's memory cannot hold {end} bytes"
                );
            }
            Arc::new(code::JsSpace {
                ram_at: STORE_AT,
                arena: (arena, arena + code::ARENA),
                guest64: guest::tm_guest_is64() != 0,
            }) as Arc<dyn tm_engine::host::Space>
        }),
        TranslatingEngine::HOT,
    );
    engine.set_cpus(cpus as usize);
    let regions = std::mem::take(&mut *REGIONS.lock().unwrap());
    let mem = engine.new_ram(backing, regions);
    // The heap the engine will need while it runs is taken from the host now, in one piece, and given back to the
    // allocator: the engine's memory then does not grow while the guest runs. Each growth makes V8 update every
    // instance that uses the memory, and there is one per translated unit and processor.
    {
        let have = (core::arch::wasm32::memory_size(0) as u64) << 16;
        let room = ((4u64 << 30) - have).saturating_sub(96 << 20).min(1 << 30);
        let mut v = Vec::<u8>::new();
        let _ = v.try_reserve_exact(room as usize);
    }
    let made = Made {
        engine,
        mem,
        shared_at,
        kicks: Mutex::new(vec![None; cpus as usize]),
    };
    assert!(MADE.set(made).is_ok(), "tm_engine_make runs once");
    shared_at
}

/// The product changed the guest-physical map (its port on the guest's memory: `MapChange`): kind 0 a region placed
/// or moved (`a`, `b`, `c`: guest address, length, offset in the store), 1 one taken away (`a`: its offset in the
/// store), 2 a region placed besides (as 0), 3 one taken away (`a`: its guest address). Returns 1 if it applied.
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_change(kind: u32, a: u64, b: u64, c: u64) -> u32 {
    let region = Region {
        guest: a,
        len: b,
        offset: c,
    };
    let change = match kind {
        0 => MapChange::Map(region),
        1 => MapChange::Unmap(a),
        2 => MapChange::Place(region),
        _ => MapChange::Remove(a),
    };
    made().mem.change(change) as u32
}

/// The product wrote guest-physical `addr..addr + len` (a device, through its port on the guest's memory).
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_written(addr: u64, len: u64) {
    made().mem.written_elsewhere(addr, len);
}

/// Make processor `k`'s vCPU on the calling thread (the one that will run it), in the state of the `len` bytes at its
/// shared place. Returns 0 if the bytes are not a state.
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_make(k: u32, len: u32) -> u32 {
    let Some(state) = read_state(k, len) else {
        return 0;
    };
    let m = made();
    let vcpu = m.engine.new_vcpu(VcpuId(k), m.mem.clone(), state);
    m.kicks.lock().unwrap()[k as usize] = Some(vcpu.kicker());
    VCPU.with(|v| *v.borrow_mut() = Some((k, vcpu)));
    1
}

/// The operating system is outside the processors (the program product's kernel): they run user mode only, and
/// their system calls and exceptions end their runs (x86-64: `Exit::Syscall`, `Exit::Exception`; AArch64: an
/// exception taken to EL1, `Exit::Exception`). Before `tm_engine_make`.
#[unsafe(no_mangle)]
pub extern "C" fn tm_engine_user_only() {
    USER_ONLY.store(true, std::sync::atomic::Ordering::Relaxed);
}

static USER_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn user_only() -> bool {
    USER_ONLY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Run this thread's vCPU until it exits (`Exit::code`; for what it does not implement, where and what are at its
/// shared place; for an exception, its vector, code and address).
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_run() -> u32 {
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (k, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        let exit = vcpu.run(&mut machine::Calls::new(*k));
        if let Exit::Exception { vector, code, addr } = &exit {
            let at = shared_of(*k);
            guest::tm_guest_put32(at + shared::EXCEPTION_VECTOR, *vector as u64);
            guest::tm_guest_put64(at + shared::EXCEPTION_CODE, *code);
            guest::tm_guest_put64(at + shared::EXCEPTION_ADDR, *addr);
        }
        if let Exit::Unsupported { pc, what } = &exit {
            let at = shared_of(*k);
            guest::tm_guest_put64(at + shared::PC, *pc);
            let text = &what.as_bytes()[..what.len().min(shared::TEXT_MOST as usize)];
            guest::tm_guest_put32(at + shared::TEXT_LEN, text.len() as u64);
            guest::tm_guest_copy_in(at + shared::TEXT, text.as_ptr(), text.len());
        }
        exit.code()
    })
}

/// This thread's vCPU's state, as bytes at its shared place: their number.
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_state() -> u32 {
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (k, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        let bytes = shared::state_bytes(&vcpu.state());
        assert!(
            bytes.len() as u64 <= shared::STATE_MOST,
            "a state fits its place"
        );
        guest::tm_guest_copy_in(shared_of(*k) + shared::STATE, bytes.as_ptr(), bytes.len());
        bytes.len() as u32
    })
}

/// Give this thread's vCPU the state of the `len` bytes at its shared place. Returns 0 if they are not a state.
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_set_state(len: u32) -> u32 {
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (k, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        match read_state(*k, len) {
            Some(state) => {
                vcpu.set_state(&state);
                1
            }
            None => 0,
        }
    })
}

/// Run this thread's vCPU (a processor whose operating system is outside it: `tm_engine_user_only`) on a program's
/// registers, in two blocks in the guest's memory that the run reads and writes in place (`pt` and `ext`: their
/// layout is `tm_cpu_x86_64::user::regs`), until it exits (`Exit::code`, its details as `tm_vcpu_run` gives them).
/// The FPU's state is taken from `ext`'s image only if `load_fpu` is 1; otherwise it is the one the vCPU has, which
/// it writes there when asked (`tm_vcpu_store_fpu`). Its page tables and control registers are those it ran with
/// (`tm_vcpu_set_pgd` changes the page tables), and what it knows of the mapping stays.
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_run_regs(pt: u64, ext: u64, load_fpu: u32) -> u32 {
    use tm_cpu_x86_64::user::{self, regs};
    let mut p = [0u8; regs::PT_REGS_BYTES];
    let mut seg = [0u8; regs::SEGMENT_BYTES];
    guest::tm_guest_copy_out(p.as_mut_ptr(), pt, p.len());
    guest::tm_guest_copy_out(seg.as_mut_ptr(), ext, seg.len());
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        let st = vcpu.state_in_place();
        user::load_regs(st, &p, &seg);
        if load_fpu == 1 {
            let mut image = [0u8; 512];
            guest::tm_guest_copy_out(image.as_mut_ptr(), ext + regs::FXSAVE as u64, 512);
            user::load_fpu(st, &image);
        }
    });
    let code = tm_vcpu_run();
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        user::store_regs(vcpu.state_in_place(), &mut p, &mut seg);
    });
    guest::tm_guest_copy_in(pt, p.as_ptr(), p.len());
    guest::tm_guest_copy_in(ext, seg.as_ptr(), seg.len());
    code
}

/// Write this thread's vCPU's FPU and SSE state as FXSAVE does into the second block at `ext` (its image: between
/// runs; the task whose state it is leaves the CPU, or the system reads it).
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_store_fpu(ext: u64) {
    use tm_cpu_x86_64::user::{self, regs};
    let mut image = [0u8; 512];
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        user::store_fpu(vcpu.state_in_place(), &mut image);
    });
    guest::tm_guest_copy_in(ext + regs::FXSAVE as u64, image.as_ptr(), 512);
}

/// This thread's vCPU's GDT (between runs): `limit + 1` bytes at linear `base`, which its programs' segment loads read
/// (a 32-bit program's TLS: Linux's GDT, which the system maps in every address space).
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_set_gdt(base: u64, limit: u32) {
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        let gdtr = &mut vcpu.state_in_place().sys.gdtr;
        gdtr.base = base;
        gdtr.limit = limit as _;
    })
}

/// This thread's vCPU runs with the page tables at `cr3` (between runs): another address space, whose translations it
/// drops, as a write of CR3 does.
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_set_pgd(cr3: u64) {
    use tm_engine::dispatch::Flush;
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        vcpu.state_in_place().sys.cr3 = cr3;
        vcpu.flush(Flush::NonGlobal);
    })
}

/// The page tables this thread's vCPU translates with changed (outside a run): `kind` 0 every translation, 1 every
/// translation but those of global pages (an address space's), 2 the translation of the page of `addr`. What a guest's
/// own invalidation does (x86's INVLPG and CR3, AArch64's TLBI), for an operating system outside the processor.
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_flush(kind: u32, addr: u64) {
    use tm_engine::dispatch::Flush;
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        vcpu.flush(match kind {
            0 => Flush::All,
            1 => Flush::NonGlobal,
            _ => Flush::Page(addr),
        });
    })
}

/// AArch64: run this thread's vCPU (a processor whose operating system is outside it: `tm_engine_user_only`) on a
/// program's registers, in two blocks in the guest's memory that the run reads and writes in place (`pt` and `ext`:
/// their layout is `tm_cpu_aarch64::user::regs`), until it exits (`Exit::code`; an exception taken to EL1 gives its
/// ESR and FAR as `tm_vcpu_run` gives an exception's details). The FPU's state is taken from `ext` only if
/// `load_fpu` is 1 (otherwise it is the one the vCPU has, which `tm_vcpu_store_fpu` writes there).
#[cfg(feature = "aarch64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_run_regs(pt: u64, ext: u64, load_fpu: u32) -> u32 {
    use tm_cpu_aarch64::user::{self, regs};
    let mut p = [0u8; regs::PT_REGS_BYTES];
    let mut tls = [0u8; regs::TLS_BYTES];
    guest::tm_guest_copy_out(p.as_mut_ptr(), pt, p.len());
    guest::tm_guest_copy_out(tls.as_mut_ptr(), ext, tls.len());
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        let st = vcpu.state_in_place();
        user::load_regs(st, &p, &tls);
        if load_fpu == 1 {
            let mut fpu = [0u8; regs::EXT_BYTES - regs::FPSR];
            guest::tm_guest_copy_out(fpu.as_mut_ptr(), ext + regs::FPSR as u64, fpu.len());
            user::load_fpu(st, &fpu);
        }
    });
    let code = tm_vcpu_run();
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        user::store_regs(vcpu.state_in_place(), &mut p, &mut tls);
    });
    guest::tm_guest_copy_in(pt, p.as_ptr(), p.len());
    guest::tm_guest_copy_in(ext, tls.as_ptr(), tls.len());
    code
}

/// AArch64: write this thread's vCPU's FPU and SIMD state into the second block at `ext` (between runs).
#[cfg(feature = "aarch64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_store_fpu(ext: u64) {
    use tm_cpu_aarch64::user::{self, regs};
    let mut fpu = [0u8; regs::EXT_BYTES - regs::FPSR];
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        user::store_fpu(vcpu.state_in_place(), &mut fpu);
    });
    guest::tm_guest_copy_in(ext + regs::FPSR as u64, fpu.as_ptr(), fpu.len());
}

/// AArch64: this thread's vCPU runs with the page tables at `ttbr0` (TTBR0_EL1, between runs): another address
/// space, whose translations it drops.
#[cfg(feature = "aarch64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_set_pgd(ttbr0: u64) {
    use tm_engine::dispatch::Flush;
    VCPU.with(|v| {
        let mut v = v.borrow_mut();
        let (_, vcpu) = v.as_mut().expect("tm_vcpu_make has not run on this thread");
        vcpu.state_in_place().sys.ttbr0_el1 = ttbr0;
        vcpu.flush(Flush::All);
    })
}

/// AArch64: a processor at EL0 (`tm_cpu_aarch64::user::user_mode`) whose MPIDR_EL1 names processor `k`, as state
/// bytes at processor `k`'s shared place (their number): what `tm_vcpu_make` makes a processor for an operating
/// system outside it with.
#[cfg(feature = "aarch64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_cpu_user_state(k: u32) -> u32 {
    let mut st = tm_cpu_aarch64::user::user_mode();
    st.sys.mpidr_el1 = 1 << 31 | k as u64;
    let bytes = shared::state_bytes(&st);
    assert!(
        bytes.len() as u64 <= shared::STATE_MOST,
        "a state fits its place"
    );
    guest::tm_guest_copy_in(shared_of(k) + shared::STATE, bytes.as_ptr(), bytes.len());
    bytes.len() as u32
}

/// Processor `k`'s attention, from any thread: `reason` 0 an interrupt may be pending, 1 stop at the next instruction
/// boundary (`KickReason`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_kick(k: u32, reason: u32) {
    if let Some(kick) = &made().kicks.lock().unwrap()[k as usize] {
        kick.kick(if reason == 0 {
            KickReason::Interrupt
        } else {
            KickReason::Stop
        });
    }
}

/// Nonzero: the page has things for this thread that it can hand over only between two calls into the modules (the
/// modules the threads that compile ahead made): the product's run gives the thread back.
#[unsafe(no_mangle)]
pub extern "C" fn tm_vcpu_inbox() -> u32 {
    code::inbox() as u32
}

/// Translate for the processors on the calling thread (a thread of its own), for as long as the machine runs.
#[unsafe(no_mangle)]
pub extern "C" fn tm_translate() {
    made().engine.serve();
}

fn read_state(k: u32, len: u32) -> Option<State> {
    let len = (len as u64).min(shared::STATE_MOST) as usize;
    let mut bytes = vec![0u8; len];
    guest::tm_guest_copy_out(bytes.as_mut_ptr(), shared_of(k) + shared::STATE, len);
    shared::state_from(&bytes)
}

/// Zeroed memory that is never freed, starting at a multiple of 64 KiB: pages the module's memory grows by, which are
/// zero and take no memory of the host until they are written. (The allocator's zeroed memory is zeroed by writing it:
/// its allocations are never pages of their own on wasm.)
fn fresh(bytes: u64) -> u64 {
    let at = core::arch::wasm32::memory_grow(0, bytes.div_ceil(1 << 16) as usize);
    assert_ne!(at, usize::MAX, "the engine's memory cannot grow by {bytes} bytes");
    (at as u64) << 16
}

/// Memory for the page to give a thread as its stack and its thread-local block in this module.
#[unsafe(no_mangle)]
pub extern "C" fn tm_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// The CPU's own CPUID (the leaves of the model, `tm_cpu_x86_64::model::cpuid`: what the engine implements), its four
/// words at `at` in the guest's memory. A product that is the machine around the processors adds its own (the
/// topology, the APIC IDs, the frequencies), as the system product's machine does.
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_cpu_cpuid(leaf: u32, subleaf: u32, at: u64) {
    for (i, w) in tm_cpu_x86_64::model::cpuid(leaf, subleaf)
        .into_iter()
        .enumerate()
    {
        guest::tm_guest_put32(at + 4 * i as u64, w as u64);
    }
}

/// A processor in 64-bit user mode (`tm_cpu_x86_64::user::user_mode_64`), as state bytes at processor `k`'s shared
/// place (their number): what `tm_vcpu_make` makes a processor for an operating system outside it with.
#[cfg(feature = "x86_64")]
#[unsafe(no_mangle)]
pub extern "C" fn tm_cpu_user_state(k: u32) -> u32 {
    let bytes = shared::state_bytes(&tm_cpu_x86_64::user::user_mode_64());
    assert!(
        bytes.len() as u64 <= shared::STATE_MOST,
        "a state fits its place"
    );
    guest::tm_guest_copy_in(shared_of(k) + shared::STATE, bytes.as_ptr(), bytes.len());
    bytes.len() as u32
}
