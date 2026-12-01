//! What the OpenGL renderer holds of the guest's, kept so that a renderer that starts empty (after a restore) can be
//! made what it was: the device's records that made it, shortened to what is still in effect. The renderer's own
//! state lives in the browser's GPU, which a saved machine does not hold; its input is only these records, and most
//! of them do not count for what it holds now.
//!
//! - Contexts (their capability set and name) and the resources attached to them; resources (how each was made) and
//!   their backings (where their pages are in the guest's memory: the pages themselves are saved with it).
//! - Each context's command stream (virgl's, `virgl_protocol.h`), per sub-context: the objects alive (the commands
//!   that made them: a shader's in its pieces) and what is set now (the last command that set each thing: a slot of a
//!   range is a thing of its own). Draws, clears, copies, transfers and queries are not kept: what they made is in
//!   the resources, whose contents are saved apart.
//!
//! A replayed command must not fail: virglrenderer marks a context in error for good at the first failure, and draws
//! nothing on it after. So what is replayed names only what exists: a handle of an object or a resource gone is
//! replayed as 0 (nothing bound), and an object made on a resource gone is left out.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_gpu_link::op;

// virgl's commands (`enum virgl_context_cmd`) and object types (`enum virgl_object_type`)
const CREATE_OBJECT: u8 = 1;
const BIND_OBJECT: u8 = 2;
const DESTROY_OBJECT: u8 = 3;
const SET_VIEWPORT_STATE: u8 = 4;
const SET_FRAMEBUFFER_STATE: u8 = 5;
const SET_VERTEX_BUFFERS: u8 = 6;
const SET_SAMPLER_VIEWS: u8 = 10;
const SET_INDEX_BUFFER: u8 = 11;
const SET_CONSTANT_BUFFER: u8 = 12;
const SET_STENCIL_REF: u8 = 13;
const SET_BLEND_COLOR: u8 = 14;
const SET_SCISSOR_STATE: u8 = 15;
const BIND_SAMPLER_STATES: u8 = 18;
const SET_POLYGON_STIPPLE: u8 = 22;
const SET_CLIP_STATE: u8 = 23;
const SET_SAMPLE_MASK: u8 = 24;
const SET_STREAMOUT_TARGETS: u8 = 25;
const SET_RENDER_CONDITION: u8 = 26;
const SET_UNIFORM_BUFFER: u8 = 27;
const SET_SUB_CTX: u8 = 28;
const CREATE_SUB_CTX: u8 = 29;
const DESTROY_SUB_CTX: u8 = 30;
const BIND_SHADER: u8 = 31;
const SET_TESS_STATE: u8 = 32;
const SET_MIN_SAMPLES: u8 = 33;
const SET_SHADER_BUFFERS: u8 = 34;
const SET_SHADER_IMAGES: u8 = 35;
const SET_FRAMEBUFFER_STATE_NO_ATTACH: u8 = 38;
const SET_ATOMIC_BUFFERS: u8 = 40;
const SET_DEBUG_FLAGS: u8 = 41;
const SET_TWEAKS: u8 = 46;

const OBJECT_SHADER: u8 = 4;
const OBJECT_SAMPLER_VIEW: u8 = 6;
const OBJECT_SURFACE: u8 = 8;
const OBJECT_QUERY: u8 = 9;
const OBJECT_STREAMOUT_TARGET: u8 = 10;
const OBJECT_MSAA_SURFACE: u8 = 11;

/// A shader's piece that goes on from the one before (`VIRGL_OBJ_SHADER_OFFSET_CONT`).
const SHADER_CONTINUED: u32 = 1 << 31;

/// A command's first word: its kind, its object type, and how many words follow (`VIRGL_CMD0`).
fn header(cmd: u8, object: u8, len: usize) -> u32 {
    cmd as u32 | (object as u32) << 8 | (len as u32) << 16
}

/// A record for the renderer, as the device sends it: its op, its words, its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub op: u32,
    pub words: Vec<u32>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replay {
    contexts: BTreeMap<u32, Context>,
    resources: BTreeMap<u32, Resource>,
    /// the scanout, if it shows one of the renderer's resources: the resource, and its rectangle (x, y, width, height)
    scanout: Option<(u32, [u32; 4])>,
    /// the order things were made and set in (each takes the next)
    seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Context {
    made: u64,
    capset: u32,
    name: Vec<u8>,
    attached: BTreeSet<u32>,
    /// the sub-context commands now go to
    current: u32,
    subs: BTreeMap<u32, Sub>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Resource {
    made: u64,
    /// `RESOURCE_CREATE`'s words (`virgl_renderer_resource_create_args`)
    create: Vec<u32>,
    /// the backing's entries: where each run of pages is in the guest's memory, and its length
    backing: Option<Vec<(u64, u32)>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Sub {
    made: u64,
    /// the objects alive, by handle: when each was made, its type, and the commands that made it
    objects: BTreeMap<u32, Object>,
    /// what is set now, by what it sets: when it was set, and the command
    set: BTreeMap<(u8, u32, u32), (u64, Vec<u32>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Object {
    made: u64,
    kind: u8,
    commands: Vec<Vec<u32>>,
}

/// How a command that sets a range of slots is laid out: words before the elements (its first word, the start slot,
/// at `start`), and each element's words.
struct Range {
    prefix: usize,
    start: usize,
    element: usize,
    /// a word of the prefix that is part of what is set (a shader type), if any
    keyed: Option<usize>,
}

fn range_of(cmd: u8) -> Option<Range> {
    let r = |prefix, start, element, keyed| {
        Some(Range {
            prefix,
            start,
            element,
            keyed,
        })
    };
    match cmd {
        SET_VIEWPORT_STATE => r(1, 0, 6, None),
        SET_SCISSOR_STATE => r(1, 0, 2, None),
        SET_SAMPLER_VIEWS | BIND_SAMPLER_STATES => r(2, 1, 1, Some(0)),
        SET_SHADER_BUFFERS => r(2, 1, 3, Some(0)),
        SET_SHADER_IMAGES => r(2, 1, 5, Some(0)),
        SET_ATOMIC_BUFFERS => r(1, 0, 3, None),
        _ => None,
    }
}

impl Replay {
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// The renderer holds nothing of the guest's.
    pub fn is_empty(&self) -> bool {
        self.contexts.is_empty() && self.resources.is_empty()
    }

    /// Everything goes (the driver reset the device).
    pub fn clear(&mut self) {
        self.contexts.clear();
        self.resources.clear();
        self.scanout = None;
    }

    /// The contexts', and the resources' ids.
    pub fn context_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.contexts.keys().copied()
    }
    pub fn resource_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.resources.keys().copied()
    }

    /// The scanout shows `resource` (0: none of the renderer's), this rectangle of it.
    pub fn scanned(&mut self, resource: u32, rect: [u32; 4]) {
        self.scanout = (resource != 0).then_some((resource, rect));
    }

    pub fn scanout(&self) -> Option<(u32, [u32; 4])> {
        self.scanout
    }

    /// The resources as a SAVE or a LOAD describes them: how many, and for each its id, target, format, width,
    /// height, depth, array size, last level and samples (from how it was made).
    pub fn described(&self) -> (u32, Vec<u8>) {
        let mut out = Vec::with_capacity(36 * self.resources.len());
        for r in self.resources.values() {
            let c = &r.create;
            // (handle, target, format, bind, width, height, depth, array size, last level, samples, flags)
            for k in [0, 1, 2, 4, 5, 6, 7, 8, 9] {
                out.extend_from_slice(&c.get(k).copied().unwrap_or(0).to_le_bytes());
            }
        }
        (self.resources.len() as u32, out)
    }

    pub fn context_created(&mut self, ctx: u32, capset: u32, name: &[u8]) {
        let made = self.next();
        let mut subs = BTreeMap::new();
        // (sub-context 0 is made with the context)
        subs.insert(
            0,
            Sub {
                made,
                ..Sub::default()
            },
        );
        self.contexts.insert(
            ctx,
            Context {
                made,
                capset,
                name: name.to_vec(),
                attached: BTreeSet::new(),
                current: 0,
                subs,
            },
        );
    }

    pub fn context_destroyed(&mut self, ctx: u32) {
        self.contexts.remove(&ctx);
    }

    pub fn attached(&mut self, ctx: u32, resource: u32, attach: bool) {
        if let Some(c) = self.contexts.get_mut(&ctx) {
            if attach {
                c.attached.insert(resource);
            } else {
                c.attached.remove(&resource);
            }
        }
    }

    pub fn resource_created(&mut self, create: &[u32]) {
        let made = self.next();
        self.resources.insert(
            create[0],
            Resource {
                made,
                create: create.to_vec(),
                backing: None,
            },
        );
    }

    pub fn resource_unreffed(&mut self, id: u32) {
        self.resources.remove(&id);
        if self.scanout.is_some_and(|(s, _)| s == id) {
            self.scanout = None;
        }
        for c in self.contexts.values_mut() {
            c.attached.remove(&id);
        }
    }

    /// A backing (each run of pages: where it is in the guest's memory, its length), or none.
    pub fn backing(&mut self, id: u32, entries: Option<Vec<(u64, u32)>>) {
        if let Some(r) = self.resources.get_mut(&id) {
            r.backing = entries;
        }
    }

    /// A command stream context `ctx` was given (little-endian words; a command cut short ends it).
    pub fn submitted(&mut self, ctx: u32, stream: &[u8]) {
        let words: Vec<u32> = stream
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let mut at = 0;
        while at < words.len() {
            let h = words[at];
            let (cmd, object, len) = (h as u8, (h >> 8) as u8, (h >> 16) as usize);
            let Some(command) = words.get(at..at + 1 + len) else {
                break;
            };
            self.command(ctx, cmd, object, command);
            at += 1 + len;
        }
    }

    fn command(&mut self, ctx: u32, cmd: u8, object: u8, command: &[u32]) {
        let seq = self.next();
        let Some(c) = self.contexts.get_mut(&ctx) else {
            return;
        };
        let p = &command[1..];
        let word = |k: usize| p.get(k).copied().unwrap_or(0);
        match cmd {
            CREATE_SUB_CTX => {
                c.subs.entry(word(0)).or_insert(Sub {
                    made: seq,
                    ..Sub::default()
                });
                return;
            }
            SET_SUB_CTX => {
                if c.subs.contains_key(&word(0)) {
                    c.current = word(0);
                }
                return;
            }
            DESTROY_SUB_CTX => {
                // (sub-context 0 stays: the renderer keeps it)
                if word(0) != 0 {
                    c.subs.remove(&word(0));
                    if c.current == word(0) {
                        c.current = 0;
                    }
                }
                return;
            }
            _ => {}
        }
        let Some(sub) = c.subs.get_mut(&c.current) else {
            return;
        };
        match cmd {
            CREATE_OBJECT => {
                let handle = word(0);
                if object == OBJECT_SHADER && word(2) & SHADER_CONTINUED != 0 {
                    if let Some(o) = sub.objects.get_mut(&handle) {
                        o.commands.push(command.to_vec());
                    }
                } else {
                    sub.objects.insert(
                        handle,
                        Object {
                            made: seq,
                            kind: object,
                            commands: vec![command.to_vec()],
                        },
                    );
                }
            }
            DESTROY_OBJECT => {
                sub.objects.remove(&word(0));
            }
            BIND_OBJECT => {
                sub.set
                    .insert((cmd, object as u32, 0), (seq, command.to_vec()));
            }
            BIND_SHADER => {
                sub.set.insert((cmd, word(1), 0), (seq, command.to_vec()));
            }
            SET_CONSTANT_BUFFER | SET_UNIFORM_BUFFER => {
                sub.set
                    .insert((cmd, word(0), word(1)), (seq, command.to_vec()));
            }
            SET_TWEAKS => {
                sub.set.insert((cmd, word(0), 0), (seq, command.to_vec()));
            }
            SET_FRAMEBUFFER_STATE
            | SET_FRAMEBUFFER_STATE_NO_ATTACH
            | SET_VERTEX_BUFFERS
            | SET_INDEX_BUFFER
            | SET_STENCIL_REF
            | SET_BLEND_COLOR
            | SET_POLYGON_STIPPLE
            | SET_CLIP_STATE
            | SET_SAMPLE_MASK
            | SET_STREAMOUT_TARGETS
            | SET_RENDER_CONDITION
            | SET_TESS_STATE
            | SET_MIN_SAMPLES
            | SET_DEBUG_FLAGS => {
                sub.set.insert((cmd, 0, 0), (seq, command.to_vec()));
            }
            _ => {
                // a range of slots: each slot is a thing of its own, set by a command of its own
                let Some(r) = range_of(cmd) else {
                    return;
                };
                if p.len() < r.prefix {
                    return;
                }
                let start = p[r.start];
                let key = r.keyed.map_or(0, |k| p[k]);
                for (k, element) in p[r.prefix..].chunks_exact(r.element).enumerate() {
                    let slot = start + k as u32;
                    let mut one = Vec::with_capacity(1 + r.prefix + r.element);
                    one.push(header(cmd, object, r.prefix + r.element));
                    one.extend_from_slice(&p[..r.prefix]);
                    one[1 + r.start] = slot;
                    one.extend_from_slice(element);
                    sub.set.insert((cmd, key, slot), (seq, one));
                }
            }
        }
    }

    /// The records that make an empty renderer what this one holds, in order: the resources and their backings
    /// (`place`: where a run of the guest's pages is for the renderer, or None if it is no longer RAM), then each
    /// context, its resources attached, and its state as command streams of at most `largest` bytes each.
    pub fn records(&self, place: impl Fn(u64, u32) -> Option<u64>, largest: usize) -> Vec<Record> {
        let mut out = Vec::new();
        let mut resources: Vec<(&u32, &Resource)> = self.resources.iter().collect();
        resources.sort_by_key(|(_, r)| r.made);
        for (&id, r) in resources {
            out.push(Record {
                op: op::RESOURCE_CREATE,
                words: r.create.clone(),
                bytes: Vec::new(),
            });
            if let Some(entries) = &r.backing {
                let mut words = vec![id, entries.len() as u32];
                let mut whole = true;
                for &(addr, len) in entries {
                    let Some(host) = place(addr, len) else {
                        whole = false;
                        break;
                    };
                    words.extend([host as u32, (host >> 32) as u32, len]);
                }
                if whole {
                    out.push(Record {
                        op: op::ATTACH_BACKING,
                        words,
                        bytes: Vec::new(),
                    });
                }
            }
        }
        let mut contexts: Vec<(&u32, &Context)> = self.contexts.iter().collect();
        contexts.sort_by_key(|(_, c)| c.made);
        for (&ctx, c) in contexts {
            out.push(Record {
                op: op::CTX_CREATE,
                words: vec![ctx, c.capset, c.name.len() as u32],
                bytes: c.name.clone(),
            });
            for &res in &c.attached {
                if self.resources.contains_key(&res) {
                    out.push(Record {
                        op: op::CTX_ATTACH,
                        words: vec![ctx, res],
                        bytes: Vec::new(),
                    });
                }
            }
            let mut commands: Vec<Vec<u32>> = Vec::new();
            let mut subs: Vec<(&u32, &Sub)> = c.subs.iter().collect();
            subs.sort_by_key(|(_, s)| s.made);
            for (&id, sub) in subs {
                if id != 0 {
                    commands.push(vec![header(CREATE_SUB_CTX, 0, 1), id]);
                }
                commands.push(vec![header(SET_SUB_CTX, 0, 1), id]);
                // the objects that can be made again (those made on a resource still attached)
                let attached = |res: u32| res == 0 || c.attached.contains(&res);
                let mut objects: Vec<(&u32, &Object)> = sub
                    .objects
                    .iter()
                    .filter(|(_, o)| attached(object_resource(o)))
                    .collect();
                objects.sort_by_key(|(_, o)| o.made);
                let alive: BTreeMap<u32, u8> = objects.iter().map(|&(&h, o)| (h, o.kind)).collect();
                for (_, o) in &objects {
                    commands.extend(o.commands.iter().cloned());
                }
                let mut set: Vec<&(u64, Vec<u32>)> = sub.set.values().collect();
                set.sort_by_key(|(seq, _)| *seq);
                for (_, command) in set {
                    commands.push(sanitized(command, &alive, &attached));
                }
            }
            commands.push(vec![header(SET_SUB_CTX, 0, 1), c.current]);
            // (as streams the link takes: whole commands, at most `largest` bytes each)
            let mut stream: Vec<u8> = Vec::new();
            let flush = |stream: &mut Vec<u8>, out: &mut Vec<Record>| {
                if !stream.is_empty() {
                    let bytes = core::mem::take(stream);
                    out.push(Record {
                        op: op::SUBMIT,
                        words: vec![ctx, bytes.len() as u32],
                        bytes,
                    });
                }
            };
            for command in commands {
                if !stream.is_empty() && stream.len() + 4 * command.len() > largest {
                    flush(&mut stream, &mut out);
                }
                for w in command {
                    stream.extend_from_slice(&w.to_le_bytes());
                }
            }
            flush(&mut stream, &mut out);
        }
        out
    }
}

/// The resource an object is made on (0: none).
fn object_resource(o: &Object) -> u32 {
    let p = &o.commands[0][1..];
    let word = |k: usize| p.get(k).copied().unwrap_or(0);
    match o.kind {
        // (`VIRGL_OBJ_*_RES_HANDLE`, counted from the command's first word)
        OBJECT_SAMPLER_VIEW | OBJECT_SURFACE | OBJECT_STREAMOUT_TARGET | OBJECT_MSAA_SURFACE => {
            word(1)
        }
        OBJECT_QUERY => word(3),
        _ => 0,
    }
}

/// A command that sets something, naming only what exists: an object's or a resource's handle that does not is 0.
fn sanitized(
    command: &[u32],
    alive: &BTreeMap<u32, u8>,
    attached: &impl Fn(u32) -> bool,
) -> Vec<u32> {
    let mut c = command.to_vec();
    let h = c[0];
    let (cmd, object) = (h as u8, (h >> 8) as u8);
    let len = c.len();
    // a handle (at word `k` of the command, the header being word 0) of an object of `kind` (0: any)
    let object_at = |c: &mut Vec<u32>, k: usize, kind: u8| {
        if k < len && c[k] != 0 && alive.get(&c[k]).is_none_or(|&t| kind != 0 && t != kind) {
            c[k] = 0;
        }
    };
    match cmd {
        BIND_OBJECT => object_at(&mut c, 1, object),
        BIND_SHADER => object_at(&mut c, 1, OBJECT_SHADER),
        BIND_SAMPLER_STATES | SET_SAMPLER_VIEWS => {
            for k in 3..len {
                object_at(&mut c, k, 0);
            }
        }
        SET_FRAMEBUFFER_STATE => {
            // nr_cbufs, the depth's surface, the colour surfaces
            for k in 2..len {
                object_at(&mut c, k, 0);
            }
        }
        SET_STREAMOUT_TARGETS => {
            for k in 2..len {
                object_at(&mut c, k, OBJECT_STREAMOUT_TARGET);
            }
        }
        SET_RENDER_CONDITION => object_at(&mut c, 1, OBJECT_QUERY),
        _ => {}
    }
    // resources named by what is set
    let resource_at = |c: &mut Vec<u32>, k: usize| {
        if k < len && !attached(c[k]) {
            c[k] = 0;
        }
    };
    match cmd {
        // stride, offset, resource: for each buffer
        SET_VERTEX_BUFFERS => {
            for k in (3..len).step_by(3) {
                resource_at(&mut c, k);
            }
        }
        SET_INDEX_BUFFER => resource_at(&mut c, 1),
        SET_UNIFORM_BUFFER => resource_at(&mut c, 5),
        SET_SHADER_BUFFERS | SET_ATOMIC_BUFFERS => resource_at(&mut c, len - 1),
        SET_SHADER_IMAGES => resource_at(&mut c, len - 1),
        _ => {}
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(commands: &[Vec<u32>]) -> Vec<u8> {
        commands
            .iter()
            .flatten()
            .flat_map(|w| w.to_le_bytes())
            .collect()
    }

    fn cmd(cmd: u8, object: u8, payload: &[u32]) -> Vec<u32> {
        let mut c = vec![header(cmd, object, payload.len())];
        c.extend_from_slice(payload);
        c
    }

    /// The commands of a context's replayed streams.
    fn replayed(r: &Replay, largest: usize) -> Vec<Vec<u32>> {
        let mut out = Vec::new();
        for rec in r.records(|a, _| Some(a + 0x1000), largest) {
            if rec.op != op::SUBMIT {
                continue;
            }
            assert!(
                rec.bytes.len() <= largest || rec.bytes.len() <= 4 * 300,
                "a stream too long"
            );
            let words: Vec<u32> = rec
                .bytes
                .chunks_exact(4)
                .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                .collect();
            let mut at = 0;
            while at < words.len() {
                let len = (words[at] >> 16) as usize;
                out.push(words[at..at + 1 + len].to_vec());
                at += 1 + len;
            }
        }
        out
    }

    fn setup() -> Replay {
        let mut r = Replay::default();
        r.resource_created(&[7, 2, 1, 2, 64, 64, 1, 1, 0, 0, 0]);
        r.backing(7, Some(vec![(0x10000, 4096), (0x30000, 8192)]));
        r.context_created(1, 2, b"gl");
        r.attached(1, 7, true);
        r
    }

    #[test]
    fn resources_contexts_and_backings_come_first_in_order() {
        let r = setup();
        let recs = r.records(|a, _| Some(a + 0x1000), 1 << 20);
        assert_eq!(recs[0].op, op::RESOURCE_CREATE);
        assert_eq!(recs[0].words, vec![7, 2, 1, 2, 64, 64, 1, 1, 0, 0, 0]);
        assert_eq!(recs[1].op, op::ATTACH_BACKING);
        assert_eq!(
            recs[1].words,
            vec![7, 2, 0x11000, 0, 4096, 0x31000, 0, 8192]
        );
        assert_eq!(
            recs[2],
            Record {
                op: op::CTX_CREATE,
                words: vec![1, 2, 2],
                bytes: b"gl".to_vec()
            }
        );
        assert_eq!(
            recs[3],
            Record {
                op: op::CTX_ATTACH,
                words: vec![1, 7],
                bytes: Vec::new()
            }
        );
        // a backing no longer in RAM is not attached
        let none = r.records(|_, _| None, 1 << 20);
        assert!(none.iter().all(|x| x.op != op::ATTACH_BACKING));
    }

    #[test]
    fn keeps_live_objects_and_the_last_of_each_setting_not_draws() {
        let mut r = setup();
        let blend = cmd(CREATE_OBJECT, 1, &[5, 0, 0, 0]);
        let shader_a = cmd(CREATE_OBJECT, OBJECT_SHADER, &[9, 1, 40, 8, 0xaaaa]);
        let shader_b = cmd(
            CREATE_OBJECT,
            OBJECT_SHADER,
            &[9, 1, SHADER_CONTINUED | 20, 0xbbbb],
        );
        let gone = cmd(CREATE_OBJECT, 2, &[6, 0]);
        r.submitted(
            1,
            &stream(&[
                blend.clone(),
                shader_a.clone(),
                shader_b.clone(),
                gone,
                cmd(BIND_OBJECT, 1, &[5]),
                cmd(SET_BLEND_COLOR, 0, &[1, 2, 3, 4]),
                cmd(8, 0, &[0; 12]), // a draw
                cmd(SET_BLEND_COLOR, 0, &[5, 6, 7, 8]),
                cmd(DESTROY_OBJECT, 0, &[6]),
                cmd(BIND_SHADER, 0, &[9, 1]),
            ]),
        );
        let got = replayed(&r, 1 << 20);
        assert_eq!(
            got,
            vec![
                cmd(SET_SUB_CTX, 0, &[0]),
                blend,
                shader_a,
                shader_b,
                cmd(BIND_OBJECT, 1, &[5]),
                cmd(SET_BLEND_COLOR, 0, &[5, 6, 7, 8]),
                cmd(BIND_SHADER, 0, &[9, 1]),
                cmd(SET_SUB_CTX, 0, &[0]),
            ]
        );
    }

    #[test]
    fn a_range_is_kept_slot_by_slot() {
        let mut r = setup();
        // views 3 and 4 of the fragment shader (type 1), then view 4 again
        r.submitted(
            1,
            &stream(&[
                cmd(CREATE_OBJECT, OBJECT_SAMPLER_VIEW, &[11, 7, 0, 0, 0, 0]),
                cmd(CREATE_OBJECT, OBJECT_SAMPLER_VIEW, &[12, 7, 0, 0, 0, 0]),
            ]),
        );
        r.submitted(
            1,
            &stream(&[
                cmd(SET_SAMPLER_VIEWS, 0, &[1, 3, 11, 12]),
                cmd(SET_SAMPLER_VIEWS, 0, &[1, 4, 11]),
            ]),
        );
        let got = replayed(&r, 1 << 20);
        let views: Vec<&Vec<u32>> = got
            .iter()
            .filter(|c| c[0] as u8 == SET_SAMPLER_VIEWS)
            .collect();
        assert_eq!(
            views,
            vec![
                &cmd(SET_SAMPLER_VIEWS, 0, &[1, 3, 11]),
                &cmd(SET_SAMPLER_VIEWS, 0, &[1, 4, 11])
            ]
        );
    }

    #[test]
    fn names_only_what_exists() {
        let mut r = setup();
        r.resource_created(&[8, 2, 1, 2, 64, 64, 1, 1, 0, 0, 0]);
        r.attached(1, 8, true);
        r.submitted(
            1,
            &stream(&[
                cmd(CREATE_OBJECT, OBJECT_SURFACE, &[20, 8, 0, 0, 0]),
                cmd(CREATE_OBJECT, OBJECT_SURFACE, &[21, 7, 0, 0, 0]),
                cmd(SET_FRAMEBUFFER_STATE, 0, &[1, 0, 20]),
                cmd(SET_VERTEX_BUFFERS, 0, &[16, 0, 8, 16, 0, 7]),
                cmd(BIND_OBJECT, 1, &[99]),
            ]),
        );
        // resource 8 goes: the surface made on it is not made again, and what named it names nothing
        r.resource_unreffed(8);
        let got = replayed(&r, 1 << 20);
        assert!(!got.contains(&cmd(CREATE_OBJECT, OBJECT_SURFACE, &[20, 8, 0, 0, 0])));
        assert!(got.contains(&cmd(CREATE_OBJECT, OBJECT_SURFACE, &[21, 7, 0, 0, 0])));
        assert!(got.contains(&cmd(SET_FRAMEBUFFER_STATE, 0, &[1, 0, 0])));
        assert!(got.contains(&cmd(SET_VERTEX_BUFFERS, 0, &[16, 0, 0, 16, 0, 7])));
        assert!(got.contains(&cmd(BIND_OBJECT, 1, &[0])));
    }

    #[test]
    fn sub_contexts_and_the_current_one() {
        let mut r = setup();
        r.submitted(
            1,
            &stream(&[
                cmd(CREATE_SUB_CTX, 0, &[2]),
                cmd(SET_SUB_CTX, 0, &[2]),
                cmd(SET_STENCIL_REF, 0, &[3]),
                cmd(SET_SUB_CTX, 0, &[0]),
                cmd(SET_STENCIL_REF, 0, &[4]),
                cmd(SET_SUB_CTX, 0, &[2]),
            ]),
        );
        let got = replayed(&r, 1 << 20);
        assert_eq!(
            got,
            vec![
                cmd(SET_SUB_CTX, 0, &[0]),
                cmd(SET_STENCIL_REF, 0, &[4]),
                cmd(CREATE_SUB_CTX, 0, &[2]),
                cmd(SET_SUB_CTX, 0, &[2]),
                cmd(SET_STENCIL_REF, 0, &[3]),
                cmd(SET_SUB_CTX, 0, &[2]),
            ]
        );
    }

    #[test]
    fn streams_are_split_at_whole_commands() {
        let mut r = setup();
        let many: Vec<Vec<u32>> = (1..=50)
            .map(|h| cmd(CREATE_OBJECT, 1, &[h, 0, 0, 0]))
            .collect();
        r.submitted(1, &stream(&many));
        let recs: Vec<Record> = r
            .records(|a, _| Some(a), 100)
            .into_iter()
            .filter(|x| x.op == op::SUBMIT)
            .collect();
        assert!(recs.len() > 1);
        assert!(
            recs.iter()
                .all(|x| x.bytes.len() <= 100 && x.words[1] as usize == x.bytes.len())
        );
        assert_eq!(replayed(&r, 100).len(), 52);
    }

    #[test]
    fn describes_the_resources_for_a_save() {
        let r = setup();
        let (count, bytes) = r.described();
        assert_eq!(count, 1);
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert_eq!(words, vec![7, 2, 1, 64, 64, 1, 1, 0, 0]);
    }

    #[test]
    fn a_destroyed_context_or_a_reset_leaves_nothing() {
        let mut r = setup();
        r.context_destroyed(1);
        assert!(
            r.records(|a, _| Some(a), 1 << 20)
                .iter()
                .all(|x| x.op != op::CTX_CREATE)
        );
        r.clear();
        assert!(r.is_empty());
    }
}
