//! The capability sets the guest asks for, filled into the link once virglrenderer runs: each set's version and size,
//! then the sets (`tm_gpu_link`'s layout).

extern crate alloc;

use alloc::string::String;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, Ordering};

use tm_gpu_link::{CAPSETS, capset_at, word};
use tm_virglrenderer_sys as v;

pub fn fill(link: &[AtomicU32]) -> Result<(), String> {
    let mut sets = [(0u32, 0usize); CAPSETS];
    for (k, set) in sets.iter_mut().enumerate() {
        let (mut version, mut size) = (0u32, 0u32);
        unsafe { v::virgl_renderer_get_cap_set(k as u32 + 1, &mut version, &mut size) };
        *set = (version, size as usize);
    }
    let sizes: [usize; CAPSETS] = core::array::from_fn(|k| sets[k].1);
    let caps = link[word::CAPS_ADDR].load(Ordering::Acquire) as usize as *mut u32;
    let room = link[word::CAPS_SIZE].load(Ordering::Acquire) as usize / 4;
    if capset_at(&sizes, CAPSETS) + sizes[CAPSETS - 1].div_ceil(4) > room {
        return Err("the capability sets do not fit".into());
    }
    for (k, &(version, size)) in sets.iter().enumerate() {
        // SAFETY: the link's capability sets' memory, of `room` words (checked above)
        unsafe {
            v::virgl_renderer_fill_caps(
                k as u32 + 1,
                version,
                caps.add(capset_at(&sizes, k + 1)) as *mut c_void,
            );
            caps.add(2 * k).write_volatile(version);
            caps.add(2 * k + 1).write_volatile(size as u32);
        }
    }
    Ok(())
}
