//! What a machine's module tells its page about the screen, in words the page reads (its draw loop: the system
//! product's and the program product's pages alike), and the screen size the page would like.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

/// What the screen shows, for the page (it reads these words): a count of changes, whether a mode is set, width,
/// height, bytes a line, where the first pixel is (its low half), bits a pixel, whether the guest uses the tablet
/// (else the pointer moves the PS/2 mouse: the page captures the pointer and sends its motion); then the virtio GPU's
/// cursor: a count of its image's changes, whether it is shown, its hot spot (x, y), where its 64 x 64 B, G, R, A
/// image is (in this module's memory), and 1 if the display has a cursor of its own (a virtio GPU); then 1 if the
/// screen is on the GPU worker's canvas (a VirGL GPU showing a resource of the renderer's); then the high half of
/// where the first pixel is, and 1 if the pixels are in the guest's memory (a frame buffer in VRAM: up to 16 GiB in)
/// rather than in this module's.
const DISPLAY_WORDS: usize = 17;
static DISPLAY: [AtomicU32; DISPLAY_WORDS] = [const { AtomicU32::new(0) }; DISPLAY_WORDS];
static PREFERRED: Mutex<(u32, u32)> = Mutex::new((0, 0));

/// What the guest shows.
pub struct Shown {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// where the first pixel is: in the guest's memory if `in_guest`, otherwise in this module's memory
    pub at: u64,
    pub in_guest: bool,
    pub bpp: u32,
    /// on the GPU worker's canvas
    pub on_gpu: bool,
}

/// The screen's words for the page (see `DISPLAY`), counted as changed when they are.
/// `cursor`: its words (shape, shown, hot x, hot y, where its image is, own).
pub fn publish_display(seen: Option<Shown>, tablet: u32, cursor: [u32; 6]) {
    let mut words = [0u32; DISPLAY_WORDS - 1];
    if let Some(s) = &seen {
        words[..6].copy_from_slice(&[1, s.width, s.height, s.stride, s.at as u32, s.bpp]);
        words[14] = (s.at >> 32) as u32;
        words[15] = s.in_guest as u32;
    }
    words[6] = tablet;
    words[7..13].copy_from_slice(&cursor);
    words[13] = seen.as_ref().is_some_and(|s| s.on_gpu) as u32;
    if DISPLAY[1..]
        .iter()
        .zip(words)
        .any(|(d, w)| d.load(SeqCst) != w)
    {
        for (d, w) in DISPLAY[1..].iter().zip(words) {
            d.store(w, SeqCst);
        }
        DISPLAY[0].fetch_add(1, SeqCst);
    }
}

/// Whether the page's screen size (0: none) is new: the guest is then told.
pub fn preferred_changed(width: u32, height: u32) -> bool {
    let want = (width, height);
    let mut p = PREFERRED.lock().unwrap();
    if width > 0 && *p != want {
        *p = want;
        true
    } else {
        false
    }
}

/// Where the screen's words are (see `DISPLAY`), for the module to export.
pub fn words() -> *const AtomicU32 {
    DISPLAY.as_ptr()
}
