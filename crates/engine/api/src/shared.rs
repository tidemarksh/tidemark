//! What the engine and a product hand each other when each is a wasm module of its own: neither can read the
//! other's memory, and both import the guest's memory. A place after the store there, which the guest does not see
//! (it is in no region of the guest-physical map), holds [`BYTES`] for each processor: what one side writes for the
//! other to read. The machine counts the place as part of its guest memory, as it does the firmware.
//!
//! A processor's bytes: [`CALL`], what a question to the machine passes or answers besides its arguments and result
//! (a register's value, CPUID's four words, AArch64's X0..X3), and after an [`crate::Exit::Exception`] its vector,
//! code and address ([`EXCEPTION_VECTOR`], [`EXCEPTION_CODE`], [`EXCEPTION_ADDR`]); [`PC`], [`TEXT_LEN`] and
//! [`TEXT`], where and what an engine does not implement ([`crate::Exit::Unsupported`]); [`STATE`], the processor's
//! state ([`state_bytes`]).

/// Bytes a processor.
pub const BYTES: u64 = 4096;
pub const CALL: u64 = 0;
/// After an exception exit (in the call's bytes, which no question uses then): a u32, a u64, a u64.
pub const EXCEPTION_VECTOR: u64 = CALL;
pub const EXCEPTION_CODE: u64 = CALL + 8;
pub const EXCEPTION_ADDR: u64 = CALL + 16;
pub const PC: u64 = 64;
pub const TEXT_LEN: u64 = 72;
pub const TEXT: u64 = 76;
/// The most bytes of text.
pub const TEXT_MOST: u64 = STATE - TEXT;
pub const STATE: u64 = 1024;
/// The most bytes of state.
pub const STATE_MOST: u64 = BYTES - STATE;

/// The place's bytes for a machine of `cpus` processors.
pub fn bytes(cpus: usize) -> u64 {
    cpus as u64 * BYTES
}

/// A processor's state as bytes: its fields in their order, a number as the little-endian bytes of its width, an
/// array as its elements, an enum as its variant's number (4 bytes), a `bool` and an `Option`'s tag as one byte.
pub fn state_bytes<S: serde::Serialize>(state: &S) -> Vec<u8> {
    use bincode::Options;
    options().serialize(state).expect("a state is bytes")
}

/// The state of [`state_bytes`] (none: the bytes are not one).
pub fn state_from<S: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<S> {
    use bincode::Options;
    options().deserialize(bytes).ok()
}

fn options() -> impl bincode::Options {
    use bincode::Options;
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_little_endian()
}
