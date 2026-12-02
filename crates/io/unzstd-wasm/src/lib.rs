//! A streaming zstd decoder (zstd's own C decoder, through `zstd-safe`), for a prepared machine's saved memory: the
//! caller writes compressed bytes at [`unzstd_input`], says how many ([`unzstd_feed`]) and takes what
//! [`unzstd_run`] decodes from [`unzstd_output`], until the input is used; then it feeds more; at the end,
//! [`unzstd_finished`] says whether the last frame was whole. One stream at a time.

use std::cell::RefCell;

use zstd_safe::{DCtx, InBuffer, OutBuffer};

/// The room for compressed bytes, and for decoded ones.
const INPUT: usize = 1 << 20;
const OUTPUT: usize = 4 << 20;

struct Stream {
    dctx: DCtx<'static>,
    input: Vec<u8>,
    fed: usize,
    used: usize,
    output: Vec<u8>,
    /// the last frame was decoded to its end
    finished: bool,
}

thread_local! {
    static STREAM: RefCell<Option<Stream>> = const { RefCell::new(None) };
}

/// Start a stream whose frames may use a window of up to 2^`window_log` bytes; 0, or -1 if it cannot.
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_new(window_log: u32) -> i32 {
    let mut dctx = DCtx::create();
    if dctx
        .set_parameter(zstd_safe::DParameter::WindowLogMax(window_log))
        .is_err()
    {
        return -1;
    }
    STREAM.with_borrow_mut(|s| {
        *s = Some(Stream {
            dctx,
            input: vec![0; INPUT],
            fed: 0,
            used: 0,
            output: vec![0; OUTPUT],
            finished: false,
        })
    });
    0
}

/// Where the next compressed bytes go (at most [`unzstd_input_room`] of them).
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_input() -> *mut u8 {
    STREAM.with_borrow_mut(|s| {
        s.as_mut()
            .map_or(std::ptr::null_mut(), |s| s.input.as_mut_ptr())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn unzstd_input_room() -> u32 {
    INPUT as u32
}

/// Where [`unzstd_run`] puts what it decodes.
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_output() -> *const u8 {
    STREAM.with_borrow(|s| s.as_ref().map_or(std::ptr::null(), |s| s.output.as_ptr()))
}

/// `n` compressed bytes are at [`unzstd_input`].
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_feed(n: u32) {
    STREAM.with_borrow_mut(|s| {
        if let Some(s) = s.as_mut() {
            s.fed = (n as usize).min(INPUT);
            s.used = 0;
        }
    });
}

/// Decode what was fed: the bytes now at [`unzstd_output`] (0: the input is used; feed more), or -1 (not zstd, or
/// broken).
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_run() -> i32 {
    STREAM.with_borrow_mut(|s| {
        let Some(s) = s.as_mut() else { return -1 };
        let mut input = InBuffer::around(&s.input[s.used..s.fed]);
        let mut output = OutBuffer::around(&mut s.output[..]);
        // (until the output is full, or the input is used and the decoder holds nothing more)
        loop {
            let before = (input.pos(), output.pos());
            let Ok(hint) = s.dctx.decompress_stream(&mut output, &mut input) else {
                return -1;
            };
            // (a call with nothing to do says nothing of the frame: after a frame's end it waits for the next)
            if (input.pos(), output.pos()) == before {
                break;
            }
            s.finished = hint == 0;
            if output.pos() == output.capacity() {
                break;
            }
        }
        s.used += input.pos();
        output.pos() as i32
    })
}

/// 1: the stream's last frame was decoded to its end; 0: it is cut short.
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_finished() -> i32 {
    STREAM.with_borrow(|s| i32::from(s.as_ref().is_some_and(|s| s.finished)))
}

/// The stream ends: its memory is given back.
#[unsafe(no_mangle)]
pub extern "C" fn unzstd_end() {
    STREAM.with_borrow_mut(|s| *s = None);
}
