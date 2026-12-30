//! How much memory is free on the card.

use burn::tensor::wgpu::wgpu::{Adapter, hal::api::Vulkan};
use std::ffi::c_void;

/// VkPhysicalDeviceMemoryBudgetPropertiesEXT (VK_EXT_memory_budget, in the Vulkan specification), and its number.
#[repr(C)]
struct Budget {
    kind: i32,
    next: *mut c_void,
    may_hold: [u64; 16],
    holds: [u64; 16],
}
const BUDGET: i32 = 1_000_237_000;
/// Vulkan 1.1, from which every instance can be asked this.
const VULKAN_1_1: u32 = 1 << 22 | 1 << 12;
/// VK_MEMORY_HEAP_DEVICE_LOCAL_BIT: the card's own memory.
const OF_THE_CARD: u32 = 1;

/// The bytes this program may still take of the card's own memory, other programs' use discounted; `None` where
/// the driver does not tell.
pub fn free(adapter: &Adapter) -> Option<u64> {
    told(adapter).map(|(may_hold, holds)| may_hold.saturating_sub(holds))
}

/// The bytes of the card's own memory this program may hold, and those it holds.
pub fn told(adapter: &Adapter) -> Option<(u64, u64)> {
    // SAFETY: the adapter is only asked questions, and outlives them.
    let card = unsafe { adapter.as_hal::<Vulkan>() }?;
    let instance = card.shared_instance();
    if instance.instance_api_version() < VULKAN_1_1 {
        return None;
    }
    let mut budget = Budget {
        kind: BUDGET,
        next: std::ptr::null_mut(),
        may_hold: [0; 16],
        holds: [0; 16],
    };
    let mut heaps = Default::default();
    let ask = |heaps: &mut _| {
        // SAFETY: the instance is of a version that has this question, and `heaps` is the struct it fills.
        unsafe {
            instance
                .raw_instance()
                .get_physical_device_memory_properties2(card.raw_physical_device(), heaps)
        }
    };
    ask(&mut heaps);
    // SAFETY (of the question that follows): `budget` is laid out as the specification says, outlives the question,
    // and a driver that does not know it leaves it as it is.
    heaps.p_next = (&raw mut budget).cast();
    ask(&mut heaps);
    let of = &heaps.memory_properties;
    let own =
        (0..of.memory_heap_count as usize).filter(|i| of.memory_heaps[*i].flags.as_raw() & OF_THE_CARD != 0);
    // the largest: some cards also have a small one the processor can write to
    let i = own.max_by_key(|i| of.memory_heaps[*i].size)?;
    (budget.may_hold[i] > 0).then(|| (budget.may_hold[i], budget.holds[i]))
}
