use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::arena::ExecArena;
use crate::codegen;
use crate::dispatch::{
    default_interpreter_trampoline, default_yield_trampoline, DispatchTable, SlotFn, VmContext,
};
use crate::hash::{SlotId, SlotKey};
use crate::ir::IrFunction;
use crate::opt;
use crate::slab::{CoatQuality, RawSlabFile, SlabManifest, SlabRecord};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintOutcome {
    Painted(CoatQuality),
    SkippedAlreadySealed,
    SkippedNotHigherQuality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionStats {
    pub live_buckets: usize,
    pub reclaimed_buckets: usize,
    pub slab_bytes_before: u64,
    pub slab_bytes_after: u64,
    pub arena_bytes_before: usize,
    pub arena_bytes_after: usize,
}

struct CallGuard<'a>(&'a AtomicUsize);

impl<'a> Drop for CallGuard<'a> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Core Code-KV persistence, W^X arena, and monotonic convergence engine.
pub struct CodeKvEngine {
    slab: RawSlabFile,
    arena: ExecArena,
    dispatch: DispatchTable,
    rt_helpers: Vec<usize>,
    rev_deps: BTreeMap<SlotId, BTreeSet<SlotId>>,
    ir_templates: BTreeMap<SlotId, IrFunction>,
    active_calls: AtomicUsize,
}

impl CodeKvEngine {
    pub fn open(
        path: impl AsRef<Path>,
        max_slots: usize,
        arena_capacity: usize,
    ) -> io::Result<Self> {
        let slab = RawSlabFile::open(path)?;
        let mut arena = ExecArena::new(arena_capacity)?;
        let dispatch = DispatchTable::new(max_slots);
        let mut rev_deps: BTreeMap<SlotId, BTreeSet<SlotId>> = BTreeMap::new();

        for (&slot_id, rec) in slab.active_records() {
            if (slot_id as usize) >= dispatch.len() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("slot_id {slot_id} exceeds max_slots {max_slots}"),
                ));
            }
            if rec.quality == CoatQuality::Dry || rec.code.is_empty() {
                continue;
            }
            let addr = arena.write_code(&rec.code)?;
            dispatch.set_native(slot_id, addr);
            for &callee in &rec.deps {
                rev_deps.entry(callee).or_default().insert(slot_id);
            }
        }

        Ok(Self {
            slab,
            arena,
            dispatch,
            rt_helpers: Vec::new(),
            rev_deps,
            ir_templates: BTreeMap::new(),
            active_calls: AtomicUsize::new(0),
        })
    }

    pub fn register_helper(&mut self, helper_idx: usize, func: SlotFn) {
        if helper_idx >= self.rt_helpers.len() {
            self.rt_helpers.resize(helper_idx + 1, 0);
        }
        self.rt_helpers[helper_idx] = func as usize;
    }

    pub fn quality(&self, slot_id: SlotId) -> CoatQuality {
        self.slab
            .active_records()
            .get(&slot_id)
            .map(|r| r.quality)
            .unwrap_or(CoatQuality::Dry)
    }

    pub fn active_key(&self, slot_id: SlotId) -> Option<SlotKey> {
        self.slab.active_records().get(&slot_id).map(|r| r.key)
    }

    pub fn manifest(&self) -> Option<&SlabManifest> {
        self.slab.manifest()
    }

    pub fn set_manifest(&mut self, manifest: &SlabManifest) -> io::Result<()> {
        self.slab.append_manifest(manifest)
    }

    fn detach_deps(&mut self, caller: SlotId) {
        if let Some(prev) = self.slab.active_records().get(&caller) {
            for &callee in &prev.deps {
                if let Some(callers) = self.rev_deps.get_mut(&callee) {
                    callers.remove(&caller);
                }
            }
        }
    }

    pub fn paint(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        inlined_deps: &[SlotId],
        raw_pic_code: &[u8],
    ) -> io::Result<PaintOutcome> {
        self.paint_inner(slot_id, key, quality, inlined_deps, raw_pic_code, false)
    }

    fn paint_inner(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        inlined_deps: &[SlotId],
        raw_pic_code: &[u8],
        force: bool,
    ) -> io::Result<PaintOutcome> {
        if (slot_id as usize) >= self.dispatch.len() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("slot_id {slot_id} out of range"),
            ));
        }
        if quality == CoatQuality::Dry {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "cannot paint with CoatQuality::Dry; use invalidate()",
            ));
        }

        if !force {
            if let Some(existing) = self.slab.active_records().get(&slot_id) {
                if existing.key == key {
                    if existing.quality == CoatQuality::Sealed {
                        return Ok(PaintOutcome::SkippedAlreadySealed);
                    }
                    if quality <= existing.quality {
                        return Ok(PaintOutcome::SkippedNotHigherQuality);
                    }
                }
            }
        }

        let addr = self.arena.write_code(raw_pic_code)?;
        let rec = SlabRecord {
            slot_id,
            key,
            quality,
            deps: inlined_deps.to_vec(),
            code: raw_pic_code.to_vec(),
        };

        self.detach_deps(slot_id);
        self.slab.append_put(&rec)?;
        for &callee in &rec.deps {
            self.rev_deps.entry(callee).or_default().insert(slot_id);
        }
        self.dispatch.set_native(slot_id, addr);

        Ok(PaintOutcome::Painted(quality))
    }

    pub fn paint_ir(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        inlined_deps: &[SlotId],
        func: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        let code = codegen::compile_host(func)
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("{e:?}")))?;
        let out = self.paint(slot_id, key, quality, inlined_deps, &code)?;
        self.ir_templates.insert(slot_id, func.clone());
        Ok(out)
    }

    pub fn paint_tiered(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        func: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        self.paint_tiered_inner(slot_id, key, quality, func, false)
    }

    /// Re-optimizes and atomically swaps `slot_id` in place even if `existing.key == key`,
    /// keeping the previous native code live in `DispatchTable` throughout compilation.
    pub fn paint_tiered_force(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        func: &IrFunction,
    ) -> io::Result<PaintOutcome> {
        self.paint_tiered_inner(slot_id, key, quality, func, true)
    }

    fn paint_tiered_inner(
        &mut self,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        func: &IrFunction,
        force: bool,
    ) -> io::Result<PaintOutcome> {
        if (slot_id as usize) >= self.dispatch.len() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("slot_id {slot_id} out of range"),
            ));
        }
        if quality == CoatQuality::Dry {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "cannot paint with CoatQuality::Dry; use invalidate()",
            ));
        }

        if !force {
            if let Some(existing) = self.slab.active_records().get(&slot_id) {
                if existing.key == key {
                    if existing.quality == CoatQuality::Sealed {
                        return Ok(PaintOutcome::SkippedAlreadySealed);
                    }
                    if quality <= existing.quality {
                        return Ok(PaintOutcome::SkippedNotHigherQuality);
                    }
                }
            }
        }

        let opt_res = opt::optimize_for_coat(slot_id, func, quality, &self.ir_templates)
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("{e:?}")))?;
        let code = codegen::compile_host(&opt_res.func)
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("{e:?}")))?;
        let out = self.paint_inner(slot_id, key, quality, &opt_res.inlined_deps, &code, force)?;
        self.ir_templates.insert(slot_id, func.clone());
        Ok(out)
    }

    /// Returns `slot_id` and all callers that transitively inlined it, without modifying
    /// `DispatchTable`, `slab`, `rev_deps`, or `ir_templates`.
    pub fn transitive_rev_deps(&self, slot_id: SlotId) -> Vec<SlotId> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(slot_id);
        queue.push_back(slot_id);

        while let Some(cur) = queue.pop_front() {
            if let Some(callers) = self.rev_deps.get(&cur) {
                for &caller in callers {
                    if visited.insert(caller) {
                        queue.push_back(caller);
                    }
                }
            }
        }

        visited.into_iter().collect()
    }

    /// Invalidates `slot_id` and transitively invalidates all caller slots that inlined it.
    pub fn invalidate(&mut self, slot_id: SlotId) -> io::Result<Vec<SlotId>> {
        if (slot_id as usize) >= self.dispatch.len() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("slot_id {slot_id} out of range"),
            ));
        }

        let invalidated = self.transitive_rev_deps(slot_id);
        for &id in &invalidated {
            self.dispatch.reset_to_interpreter(id);
            self.detach_deps(id);
            self.ir_templates.remove(&id);
            if self.slab.active_records().contains_key(&id) {
                self.slab.append_invalidate(id)?;
            }
        }

        Ok(invalidated)
    }

    pub fn dispatch_slot_ptr(&self, slot_id: SlotId) -> *const AtomicUsize {
        assert!(
            (slot_id as usize) < self.dispatch.len(),
            "slot_id {slot_id} exceeds max_slots {}",
            self.dispatch.len()
        );
        unsafe { self.dispatch.base_ptr().add(slot_id as usize) }
    }

    pub fn dispatch_base_ptr(&self) -> *const AtomicUsize {
        self.dispatch.base_ptr()
    }

    pub fn rt_helpers_ptr(&self) -> *const usize {
        self.rt_helpers.as_ptr()
    }

    pub fn active_calls_ptr(&self) -> *const AtomicUsize {
        &self.active_calls as *const AtomicUsize
    }

    pub fn call_with_context(
        &self,
        slot_id: SlotId,
        self_val: i64,
        runtime_data: *mut core::ffi::c_void,
        a: i64,
        b: i64,
        fallback_value: i64,
    ) -> (i64, u64) {
        self.active_calls.fetch_add(1, Ordering::AcqRel);
        let _guard = CallGuard(&self.active_calls);

        let mut ctx = VmContext {
            dispatch_base: self.dispatch.base_ptr(),
            rt_helpers: self.rt_helpers.as_ptr(),
            interp_hits: 0,
            fallback_value,
            deopt_trampoline: default_interpreter_trampoline as *const () as usize,
            self_val,
            runtime_data,
            reductions: i64::MAX / 2,
            yield_trampoline: default_yield_trampoline as *const () as usize,
        };
        let fn_ptr = self.dispatch.get(slot_id);
        let res = unsafe { fn_ptr(&mut ctx as *mut VmContext, a, b) };
        (res, ctx.interp_hits)
    }

    pub fn call(&self, slot_id: SlotId, a: i64, b: i64, fallback_value: i64) -> (i64, u64) {
        self.call_with_context(slot_id, 0, core::ptr::null_mut(), a, b, fallback_value)
    }

    pub fn arena_used(&self) -> usize {
        self.arena.used()
    }

    pub fn slab_file_len(&self) -> io::Result<u64> {
        self.slab.file_len()
    }

    pub fn live_buckets(&self) -> usize {
        self.slab.live_record_count()
    }

    pub fn superseded_buckets(&self) -> usize {
        self.slab.dead_records()
    }

    pub fn compact(&mut self) -> io::Result<CompactionStats> {
        if self.active_calls.load(Ordering::Acquire) != 0 {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "cannot compact while native calls are active",
            ));
        }

        let slab_bytes_before = self.slab.file_len()?;
        let arena_bytes_before = self.arena.used();
        let reclaimed_buckets = self.slab.dead_records();

        let mut new_arena = ExecArena::new(self.arena.capacity())?;
        let mut live_addrs = BTreeMap::new();
        for (&slot_id, rec) in self.slab.active_records() {
            if rec.quality == CoatQuality::Dry || rec.code.is_empty() {
                continue;
            }
            let addr = new_arena.write_code(&rec.code)?;
            live_addrs.insert(slot_id, addr);
        }

        // Flip every slot's dispatch entry atomically to the new arena or interpreter fallback
        // before dropping (munmapping) the old arena.
        for slot_id in 0..self.dispatch.len() as SlotId {
            if let Some(&addr) = live_addrs.get(&slot_id) {
                self.dispatch.set_native(slot_id, addr);
            } else {
                self.dispatch.reset_to_interpreter(slot_id);
            }
        }

        self.arena = new_arena;
        let slab_bytes_after = self.slab.compact()?;

        Ok(CompactionStats {
            live_buckets: live_addrs.len(),
            reclaimed_buckets,
            slab_bytes_before,
            slab_bytes_after,
            arena_bytes_before,
            arena_bytes_after: self.arena.used(),
        })
    }
}
