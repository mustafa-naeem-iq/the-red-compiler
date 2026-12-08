use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hash::SlotId;

pub type SlotFn = unsafe extern "C" fn(ctx: *mut VmContext, a: i64, b: i64) -> i64;

#[repr(C)]
pub struct VmContext {
    pub dispatch_base: *const AtomicUsize,
    pub rt_helpers: *const usize,
    pub interp_hits: u64,
    pub fallback_value: i64,
    pub deopt_trampoline: usize,
    pub self_val: i64,
    pub runtime_data: *mut core::ffi::c_void,
    pub reductions: i64,
    pub yield_trampoline: usize,
}

/// Default no-op reduction yield trampoline.
pub unsafe extern "C" fn default_yield_trampoline(_ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    0
}

/// Default cold/invalidated fallback trampoline incrementing `interp_hits`.
pub unsafe extern "C" fn default_interpreter_trampoline(
    ctx: *mut VmContext,
    _a: i64,
    _b: i64,
) -> i64 {
    if ctx.is_null() {
        return 0;
    }
    (*ctx).interp_hits = (*ctx).interp_hits.wrapping_add(1);
    (*ctx).fallback_value
}

/// Lock-free atomic slot dispatch table.
pub struct DispatchTable {
    slots: Box<[AtomicUsize]>,
}

impl DispatchTable {
    pub fn new(max_slots: usize) -> Self {
        let fallback = default_interpreter_trampoline as *const () as usize;
        let slots = (0..max_slots)
            .map(|_| AtomicUsize::new(fallback))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { slots }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn base_ptr(&self) -> *const AtomicUsize {
        self.slots.as_ptr()
    }

    pub fn get(&self, slot_id: SlotId) -> SlotFn {
        let addr = self.slots[slot_id as usize].load(Ordering::Acquire);
        unsafe { core::mem::transmute::<usize, SlotFn>(addr) }
    }

    pub fn set_native(&self, slot_id: SlotId, fn_addr: usize) {
        self.slots[slot_id as usize].store(fn_addr, Ordering::Release);
    }

    pub fn reset_to_interpreter(&self, slot_id: SlotId) {
        self.slots[slot_id as usize].store(
            default_interpreter_trampoline as *const () as usize,
            Ordering::Release,
        );
    }
}
