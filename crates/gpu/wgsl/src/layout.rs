//! How Vulkan's descriptor bindings become WebGPU's: set `s` is bind group `s`; in it, each binding's descriptors take
//! WebGPU binding numbers one after another, in the order of their binding numbers (a combined image sampler takes two:
//! its texture, then its sampler). Push constants are a uniform buffer: binding 0 of the group after the sets.

use alloc::vec::Vec;

/// What a Vulkan binding holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    UniformBuffer,
    UniformBufferDynamic,
    StorageBuffer,
    StorageBufferDynamic,
    CombinedImageSampler,
    SampledImage,
    Sampler,
    StorageImage,
    InputAttachment,
}

impl Kind {
    /// WebGPU bindings per descriptor.
    pub fn parts(self) -> u32 {
        if self == Kind::CombinedImageSampler {
            2
        } else {
            1
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Binding {
    pub binding: u32,
    pub kind: Kind,
    pub count: u32,
}

/// A descriptor set layout: its bindings in order of their numbers.
#[derive(Clone, Debug, Default)]
pub struct Set {
    pub bindings: Vec<Binding>,
}

/// Which part of a combined image sampler.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Texture,
    Sampler,
}

impl Set {
    /// Make a set from bindings in any order.
    pub fn new(mut bindings: Vec<Binding>) -> Set {
        bindings.sort_by_key(|b| b.binding);
        Set { bindings }
    }

    /// The WebGPU binding of descriptor `element` of binding `binding` (its `part`, if a combined image sampler), and
    /// the Vulkan binding's description; None if the set has no such binding.
    pub fn wgpu(&self, binding: u32, element: u32, part: Part) -> Option<(u32, Binding)> {
        let mut next = 0;
        for b in &self.bindings {
            if b.binding == binding {
                let extra = if b.kind == Kind::CombinedImageSampler && part == Part::Sampler {
                    1
                } else {
                    0
                };
                return Some((next + element * b.kind.parts() + extra, *b));
            }
            next += b.count * b.kind.parts();
        }
        None
    }

    /// How many WebGPU bindings the set takes.
    pub fn wgpu_count(&self) -> u32 {
        self.bindings.iter().map(|b| b.count * b.kind.parts()).sum()
    }
}

/// A pipeline layout: its sets, and the size of its push constants (0: none).
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub sets: Vec<Set>,
    pub push_constants: u32,
}

impl Layout {
    /// The bind group of the push constants' buffer.
    pub fn push_group(&self) -> u32 {
        self.sets.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn bindings_take_numbers_in_order() {
        let set = Set::new(vec![
            Binding {
                binding: 3,
                kind: Kind::Sampler,
                count: 1,
            },
            Binding {
                binding: 0,
                kind: Kind::UniformBuffer,
                count: 2,
            },
            Binding {
                binding: 1,
                kind: Kind::CombinedImageSampler,
                count: 2,
            },
        ]);
        assert_eq!(set.wgpu(0, 0, Part::Texture).map(|w| w.0), Some(0));
        assert_eq!(set.wgpu(0, 1, Part::Texture).map(|w| w.0), Some(1));
        assert_eq!(set.wgpu(1, 0, Part::Texture).map(|w| w.0), Some(2));
        assert_eq!(set.wgpu(1, 0, Part::Sampler).map(|w| w.0), Some(3));
        assert_eq!(set.wgpu(1, 1, Part::Texture).map(|w| w.0), Some(4));
        assert_eq!(set.wgpu(1, 1, Part::Sampler).map(|w| w.0), Some(5));
        assert_eq!(set.wgpu(3, 0, Part::Texture).map(|w| w.0), Some(6));
        assert_eq!(set.wgpu(2, 0, Part::Texture), None);
        assert_eq!(set.wgpu_count(), 7);
    }
}
