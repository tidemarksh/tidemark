//! The platform-level interrupt controller (SiFive's PLIC, `riscv,plic0`) as QEMU's virt has it: 95 sources with 3
//! bits of priority, two contexts for each hart (its M-mode's, unused here, and its S-mode's), level-triggered
//! sources behind gateways (a source raised again only once its claim is completed).

use serde::{Deserialize, Serialize};

use crate::irq::SOURCES;

const WORDS: usize = SOURCES as usize / 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Context {
    enable: [u32; WORDS],
    threshold: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plic {
    priority: Vec<u32>,
    /// the sources' lines as they stand
    level: [u32; WORDS],
    pending: [u32; WORDS],
    /// claimed and not completed yet
    claimed: [u32; WORDS],
    contexts: Vec<Context>,
}

/// Register offsets.
const PENDING: u64 = 0x1000;
const ENABLE: u64 = 0x2000;
const ENABLE_STRIDE: u64 = 0x80;
const CONTEXT: u64 = 0x20_0000;
const CONTEXT_STRIDE: u64 = 0x1000;

/// The bytes of the controller's registers for `harts` harts.
pub fn size(harts: usize) -> u64 {
    CONTEXT + 2 * harts as u64 * CONTEXT_STRIDE
}

impl Plic {
    pub fn new(harts: usize) -> Plic {
        Plic {
            priority: vec![0; SOURCES as usize],
            level: [0; WORDS],
            pending: [0; WORDS],
            claimed: [0; WORDS],
            contexts: vec![
                Context {
                    enable: [0; WORDS],
                    threshold: 0,
                };
                2 * harts
            ],
        }
    }

    fn bit(src: u32) -> (usize, u32) {
        ((src / 32) as usize, 1 << (src % 32))
    }

    /// Source `src`'s line.
    pub fn set(&mut self, src: u32, up: bool) {
        let (w, b) = Self::bit(src);
        if up {
            self.level[w] |= b;
            // (the gateway passes it on unless a claim of it is not completed)
            if self.claimed[w] & b == 0 {
                self.pending[w] |= b;
            }
        } else {
            self.level[w] &= !b;
            self.pending[w] &= !b;
        }
    }

    /// The pending source context `c` would be given by a claim: the highest priority above its threshold, the lowest
    /// number among equals.
    fn best(&self, c: usize) -> Option<u32> {
        let ctx = &self.contexts[c];
        let mut best: Option<(u32, u32)> = None;
        for w in 0..WORDS {
            let mut bits = self.pending[w] & ctx.enable[w];
            while bits != 0 {
                let src = 32 * w as u32 + bits.trailing_zeros();
                bits &= bits - 1;
                let p = self.priority[src as usize];
                if p > ctx.threshold && best.is_none_or(|(bp, _)| p > bp) {
                    best = Some((p, src));
                }
            }
        }
        best.map(|(_, s)| s)
    }

    /// Hart `k`'s S-mode external interrupt line (SEIP).
    pub fn seip(&self, k: usize) -> bool {
        self.best(2 * k + 1).is_some()
    }

    pub fn read(&mut self, off: u64) -> u32 {
        match off {
            0..PENDING => self.priority.get((off / 4) as usize).copied().unwrap_or(0),
            PENDING..ENABLE => self
                .pending
                .get(((off - PENDING) / 4) as usize)
                .copied()
                .unwrap_or(0),
            ENABLE..CONTEXT => {
                let (c, w) = (
                    ((off - ENABLE) / ENABLE_STRIDE) as usize,
                    ((off - ENABLE) % ENABLE_STRIDE / 4) as usize,
                );
                self.contexts
                    .get(c)
                    .and_then(|ctx| ctx.enable.get(w).copied())
                    .unwrap_or(0)
            }
            _ => {
                let (c, r) = (
                    ((off - CONTEXT) / CONTEXT_STRIDE) as usize,
                    (off - CONTEXT) % CONTEXT_STRIDE,
                );
                if c >= self.contexts.len() {
                    return 0;
                }
                match r {
                    0 => self.contexts[c].threshold,
                    // claim
                    4 => match self.best(c) {
                        Some(src) => {
                            let (w, b) = Self::bit(src);
                            self.pending[w] &= !b;
                            self.claimed[w] |= b;
                            src
                        }
                        None => 0,
                    },
                    _ => 0,
                }
            }
        }
    }

    pub fn write(&mut self, off: u64, v: u32) {
        match off {
            0..PENDING => {
                let src = (off / 4) as usize;
                if src != 0 && src < self.priority.len() {
                    self.priority[src] = v & 7;
                }
            }
            PENDING..ENABLE => {}
            ENABLE..CONTEXT => {
                let (c, w) = (
                    ((off - ENABLE) / ENABLE_STRIDE) as usize,
                    ((off - ENABLE) % ENABLE_STRIDE / 4) as usize,
                );
                if let Some(e) = self
                    .contexts
                    .get_mut(c)
                    .and_then(|ctx| ctx.enable.get_mut(w))
                {
                    // (source 0 does not exist)
                    *e = if w == 0 { v & !1 } else { v };
                }
            }
            _ => {
                let (c, r) = (
                    ((off - CONTEXT) / CONTEXT_STRIDE) as usize,
                    (off - CONTEXT) % CONTEXT_STRIDE,
                );
                if c >= self.contexts.len() {
                    return;
                }
                match r {
                    0 => self.contexts[c].threshold = v & 7,
                    // completion: the gateway passes the source on again, still up if its line is
                    4 if v < SOURCES => {
                        let (w, b) = Self::bit(v);
                        if self.claimed[w] & b != 0 {
                            self.claimed[w] &= !b;
                            if self.level[w] & b != 0 {
                                self.pending[w] |= b;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// The controller's view of source `src`, for diagnosis.
    pub fn describe(&self, src: u32) -> String {
        let (w, b) = Self::bit(src);
        format!(
            "source {src}: priority {} level {} pending {} claimed {}",
            self.priority[src as usize],
            self.level[w] & b != 0,
            self.pending[w] & b != 0,
            self.claimed[w] & b != 0
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_claimed_completed_and_raised_again_while_up() {
        let mut p = Plic::new(2);
        // hart 1's S-mode context is 3
        p.write(10 * 4, 1);
        p.write(ENABLE + 3 * ENABLE_STRIDE, 1 << 10);
        p.set(10, true);
        assert!(p.seip(1) && !p.seip(0));
        assert_eq!(p.read(CONTEXT + 3 * CONTEXT_STRIDE + 4), 10);
        assert!(!p.seip(1));
        // still up: pending again once completed
        p.write(CONTEXT + 3 * CONTEXT_STRIDE + 4, 10);
        assert!(p.seip(1));
        // a threshold at the priority masks it
        p.write(CONTEXT + 3 * CONTEXT_STRIDE, 1);
        assert!(!p.seip(1));
        p.write(CONTEXT + 3 * CONTEXT_STRIDE, 0);
        p.set(10, false);
        assert!(!p.seip(1));
        assert_eq!(p.read(CONTEXT + 3 * CONTEXT_STRIDE + 4), 0);
    }

    #[test]
    fn the_highest_priority_is_claimed_first() {
        let mut p = Plic::new(1);
        p.write(10 * 4, 2);
        p.write(33 * 4, 5);
        p.write(ENABLE + ENABLE_STRIDE, 1 << 10);
        p.write(ENABLE + ENABLE_STRIDE + 4, 1 << 1);
        p.set(10, true);
        p.set(33, true);
        assert_eq!(p.read(CONTEXT + CONTEXT_STRIDE + 4), 33);
        assert_eq!(p.read(CONTEXT + CONTEXT_STRIDE + 4), 10);
    }
}
