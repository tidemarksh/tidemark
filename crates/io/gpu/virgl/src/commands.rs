//! The ring's records turned into virglrenderer's calls: contexts, resources and their backings, transfers, the
//! command streams the guest submits, the scanout and its flushes (to `present`), the cursor's image, the reset.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};

use tm_gpu_link::{Event, Local, Record, Shared, op, word};
use tm_virglrenderer_sys as v;

use crate::present::Present;
use crate::stats::Stats;
use tm_gpu_rt::now;

unsafe extern "C" {
    fn free(p: *mut c_void);
}

pub struct Commands {
    /// the cursor's image in the link
    cursor: *mut u32,
    /// each resource's backing: the iovec array virglrenderer keeps a pointer to, and the records its entries point to
    /// (the pages' places in the guest's memory: `guest_iov`)
    backings: BTreeMap<u32, (Vec<v::iovec>, Vec<u64>)>,
    /// a save or a load asked for, until it is done (nothing after it is run meanwhile)
    pub work: Option<crate::save::Work>,
}

/// The records of places in the guest's memory that iovec entries point to (the guest's
/// pages are in the guest's memory, which C here cannot point into, and an iovec's base is a 32-bit pointer): each
/// resource's records, by where they start and end in this module's memory.
static RECORDS: tm_gpu_rt::Global<BTreeMap<usize, usize>> = tm_gpu_rt::Global::new(BTreeMap::new());

/// (for virglrenderer, include/tm_guest.h) whether `base` is a record of a place in the guest's memory; the place to
/// `place`, unless it is null.
///
/// # Safety
/// `place` is null or points to a u64 of this module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gpu_guest_iov(base: *const c_void, place: *mut u64) -> bool {
    let at = base as usize;
    let found = RECORDS.with(|r| {
        r.range(..=at)
            .next_back()
            .is_some_and(|(&start, &end)| at < end && (at - start).is_multiple_of(8))
    });
    if found && !place.is_null() {
        // SAFETY: a record, inside a resource's records, which live while they are registered
        unsafe { *place = *(base as *const u64) };
    }
    found
}

impl Commands {
    /// The commands of the link at `link`.
    pub fn new(link: *mut u8) -> Commands {
        Commands {
            // SAFETY: within the link
            cursor: unsafe { link.add(tm_gpu_link::CURSOR) } as *mut u32,
            backings: BTreeMap::new(),
            work: None,
        }
    }

    fn drop_backing(&mut self, id: u32) {
        if self.backings.contains_key(&id) {
            // (virglrenderer may write the resource back to its pages as it lets them go: the records stay until then)
            unsafe {
                v::virgl_renderer_resource_detach_iov(
                    id as c_int,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )
            };
            if let Some((_, records)) = self.backings.remove(&id) {
                RECORDS.with(|r| r.remove(&(records.as_ptr() as usize)));
            }
        }
    }

    /// Run one record (its fence is the caller's).
    pub fn run(
        &mut self,
        rec: Record<'_>,
        link: &Local,
        present: &mut Present,
        mut stats: Option<&mut Stats>,
    ) {
        let a = |k: usize| rec.arg(k);
        // (the record's words and bytes, in the ring: virglrenderer copies what it keeps)
        let after = |words: usize| rec.bytes_after(words).as_ptr() as *mut c_void;
        unsafe {
            match rec.op() {
                op::CTX_CREATE => {
                    // (a context of the VIRGL or VIRGL2 set; 0: made without context init)
                    let name = after(3) as *const c_char;
                    match a(1) {
                        0 => v::virgl_renderer_context_create(a(0), a(2), name),
                        set => v::virgl_renderer_context_create_with_flags(a(0), set, a(2), name),
                    };
                }
                op::CTX_DESTROY => v::virgl_renderer_context_destroy(a(0)),
                op::CTX_ATTACH => {
                    v::virgl_renderer_ctx_attach_resource(a(0) as c_int, a(1) as c_int)
                }
                op::CTX_DETACH => {
                    v::virgl_renderer_ctx_detach_resource(a(0) as c_int, a(1) as c_int)
                }
                op::RESOURCE_CREATE => {
                    // (the record's words are virgl_renderer_resource_create_args, in its order)
                    v::virgl_renderer_resource_create(
                        after(0) as *mut v::virgl_renderer_resource_create_args,
                        core::ptr::null_mut(),
                        0,
                    );
                }
                op::RESOURCE_UNREF => {
                    self.drop_backing(a(0));
                    v::virgl_renderer_resource_unref(a(0));
                    present.forget(a(0));
                }
                op::ATTACH_BACKING => {
                    let (id, count) = (a(0), a(1) as usize);
                    self.drop_backing(id);
                    // (each entry points to the record of its pages' place in the guest's memory; the records do
                    // not move while they are registered)
                    let records: Vec<u64> = (0..count)
                        .map(|k| a(2 + 3 * k) as u64 | (a(3 + 3 * k) as u64) << 32)
                        .collect();
                    let mut iov: Vec<v::iovec> = (0..count)
                        .map(|k| v::iovec {
                            iov_base: records.as_ptr().wrapping_add(k) as *mut c_void,
                            iov_len: a(4 + 3 * k) as usize,
                        })
                        .collect();
                    let start = records.as_ptr() as usize;
                    RECORDS.with(|r| r.insert(start, start + 8 * count));
                    if v::virgl_renderer_resource_attach_iov(
                        id as c_int,
                        iov.as_mut_ptr(),
                        count as c_int,
                    ) == 0
                    {
                        self.backings.insert(id, (iov, records));
                    } else {
                        RECORDS.with(|r| r.remove(&start));
                    }
                }
                op::DETACH_BACKING => self.drop_backing(a(0)),
                c @ (op::TRANSFER_TO_HOST | op::TRANSFER_FROM_HOST) => {
                    let offset = a(11) as u64 | (a(12) as u64) << 32;
                    let bx = after(5) as *mut v::virgl_box;
                    if c == op::TRANSFER_TO_HOST {
                        v::virgl_renderer_transfer_write_iov(
                            a(0),
                            a(1),
                            a(2) as c_int,
                            a(3),
                            a(4),
                            bx,
                            offset,
                            core::ptr::null_mut(),
                            0,
                        );
                    } else {
                        v::virgl_renderer_transfer_read_iov(
                            a(0),
                            a(1),
                            a(2),
                            a(3),
                            a(4),
                            bx,
                            offset,
                            core::ptr::null_mut(),
                            0,
                        );
                    }
                }
                op::SUBMIT => {
                    crate::webgl::memory::next_frame();
                    let t = now();
                    v::virgl_renderer_submit_cmd(after(2), a(0) as c_int, (a(1) / 4) as c_int);
                    if let Some(s) = stats.as_deref_mut() {
                        s.submitted(now() - t);
                    }
                }
                op::SCANOUT => present.scanout(a(0), a(3), a(4)),
                op::FLUSH => present.flushed(a(0)),
                op::CURSOR => self.cursor(a(0), link),
                // (this renderer makes no blobs: its capability sets do not offer them, so its guest driver asks for
                // none; one it is asked to place cannot be mapped)
                op::RESOURCE_CREATE_BLOB | op::UNMAP_BLOB => {}
                op::MAP_BLOB => {
                    let _ = tm_gpu_link::post(link, Event::mapped(a(0), None));
                }
                op::SHARE_BLOB => crate::shared::share(
                    a(0),
                    a(1) as u64 | (a(2) as u64) << 32,
                    a(3) as u64 | (a(4) as u64) << 32,
                ),
                op::SAVE => {
                    let resources = crate::save::Described::all(a(0), rec.bytes_after(1));
                    self.work = Some(crate::save::Work::Save(resources));
                }
                op::LOAD => {
                    let resources = crate::save::Described::all(a(0), rec.bytes_after(1));
                    self.work = Some(crate::save::Work::Load(resources));
                }
                op::RESET => {
                    let ids: Vec<u32> = self.backings.keys().copied().collect();
                    for id in ids {
                        self.drop_backing(id);
                    }
                    v::virgl_renderer_reset();
                    present.scanout(0, 0, 0);
                }
                _ => {}
            }
        }
        if let Some(s) = stats {
            s.records += 1;
        }
    }

    /// The cursor's image read back into the link's (64 x 64, B, G, R, A as the guest drew it).
    fn cursor(&mut self, resource: u32, link: &Local) {
        let side = tm_gpu_link::CURSOR_SIDE;
        let (mut width, mut height) = (0u32, 0u32);
        let data = unsafe { v::virgl_renderer_get_cursor_data(resource, &mut width, &mut height) }
            as *mut u32;
        if data.is_null() {
            return;
        }
        let out = self.cursor;
        // SAFETY: the link's cursor image (side x side words), and virglrenderer's copy (width x height), freed here
        unsafe {
            core::ptr::write_bytes(out, 0, side * side);
            for y in 0..(height as usize).min(side) {
                core::ptr::copy_nonoverlapping(
                    data.add(y * width as usize),
                    out.add(y * side),
                    (width as usize).min(side),
                );
            }
            free(data as *mut c_void);
        }
        link.store(
            word::CURSOR_SHAPE,
            link.load(word::CURSOR_SHAPE).wrapping_add(1),
        );
    }
}
