//! A machine kind's translating engine, as whoever builds a machine with it makes and reports it (the browser entry,
//! `tm-run`). Every instruction set's translating engine implements it.

use std::sync::Arc;

use crate::host::{RtFn, Space};

pub trait Translator: tm_engine_api::Engine + Sized {
    /// The translation threshold the engine is made with unless told otherwise (entries into a function).
    const HOT: u32;
    /// The engine: it asks `make_space` for the memory it runs in (given the bytes of guest memory the machine
    /// needs), and translates a function once it has been entered `hot` times.
    fn make(make_space: Box<dyn FnOnce(u64) -> Arc<dyn Space> + Send>, hot: u32) -> Self;
    /// The runtime functions its translated code imports (a native host hands them to the modules it compiles; in
    /// the browser the page gives the module's exports).
    fn runtime() -> Vec<RtFn>;
    /// Instructions a vCPU ran by the reference meaning.
    fn steps(v: &Self::Vcpu) -> u64;
    /// A vCPU's counts, for the log.
    fn report(v: &Self::Vcpu) -> String;
    /// The machine has this many processors (told once, before the first vCPU is made).
    fn set_cpus(&self, _cpus: usize) {}
    /// How long a built module may go unused before it is dropped (before the RAM is made).
    fn set_idle(&self, _ns: u64) {}
    /// Above how many slots taken the engine gives back those no unit needs (before the RAM is made).
    fn set_return_above(&self, _slots: u64) {}
    /// Translate for the vCPUs on the calling thread, a thread of its own, for as long as the machine runs; returns
    /// at once for an engine that translates on the vCPUs' threads.
    fn serve(&self) {}
}
