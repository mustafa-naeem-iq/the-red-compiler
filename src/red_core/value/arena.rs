use std::mem::size_of;
use std::sync::Arc;

use super::{HeapError, RedValue};

/// Compact 12-byte handle to a contiguous slice inside one of `HeapArena`'s slabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArenaSlice {
    pub offset: u32,
    pub len: u32,
    pub cap: u32,
}

impl ArenaSlice {
    pub const EMPTY: Self = Self {
        offset: 0,
        len: 0,
        cap: 0,
    };

    #[inline]
    pub const fn start(self) -> usize {
        self.offset as usize
    }

    #[inline]
    pub const fn end(self) -> usize {
        (self.offset as usize) + (self.len as usize)
    }
}

/// Compact `Copy` metadata entry for a Ruby Hash backed by `map_entries_slab` and `map_index_slab`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArenaMap {
    pub entries: ArenaSlice,
    pub index: ArenaSlice,
    pub default_val: RedValue,
    pub tombstones: u32,
}

/// Fixed-size `Copy` slot descriptor stored in `HeapArena::slots`.
/// Strictly `<= 24` bytes with zero `Drop` glue.
#[derive(Clone, Copy, Debug)]
pub(crate) enum HeapSlot {
    Str(ArenaSlice),
    Array(ArenaSlice),
    Object { class_id: u32, fields: ArenaSlice },
    Closure { slot_id: u32, env: ArenaSlice },
    Map(u32),
    FrozenBin(u32),
    Float(f64),
    Range(u32),
    Regex { pattern: ArenaSlice, flags: u8 },
}

const _: () = assert!(size_of::<ArenaSlice>() == 12);
const _: () = assert!(size_of::<HeapSlot>() <= 24);
const _: () = assert!(!std::mem::needs_drop::<HeapSlot>());

/// Per-actor contiguous bump/slab arena. Lazily boxed inside `ActorHeap`.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeapArena {
    pub words: Vec<i64>,
    pub slots: Vec<HeapSlot>,
    pub str_slab: Vec<u8>,
    pub val_slab: Vec<RedValue>,
    pub field_slab: Vec<(u32, RedValue)>,
    pub map_entries_slab: Vec<(RedValue, RedValue)>,
    pub map_index_slab: Vec<u32>,
    pub maps: Vec<ArenaMap>,
    pub ranges: Vec<(i64, i64, bool)>,
    pub frozen_bins: Vec<Arc<[u8]>>,
    pub dead_bytes: usize,
}

pub(crate) const COMPACTION_MIN_DEAD_BYTES: usize = 64 * 1024;

impl HeapArena {
    #[inline]
    pub fn bumped_bytes(&self) -> usize {
        self.slots.len().saturating_mul(size_of::<HeapSlot>())
            .saturating_add(self.str_slab.len())
            .saturating_add(self.val_slab.len().saturating_mul(size_of::<RedValue>()))
            .saturating_add(
                self.field_slab
                    .len()
                    .saturating_mul(size_of::<(u32, RedValue)>()),
            )
            .saturating_add(
                self.map_entries_slab
                    .len()
                    .saturating_mul(size_of::<(RedValue, RedValue)>()),
            )
            .saturating_add(self.map_index_slab.len().saturating_mul(size_of::<u32>()))
            .saturating_add(self.maps.len().saturating_mul(size_of::<ArenaMap>()))
            .saturating_add(self.ranges.len().saturating_mul(size_of::<(i64, i64, bool)>()))
            .saturating_add(self.frozen_bins.len().saturating_mul(size_of::<Arc<[u8]>>()))
    }

    #[inline]
    pub fn needs_compaction(&self) -> bool {
        self.dead_bytes >= COMPACTION_MIN_DEAD_BYTES
            && self.dead_bytes.saturating_mul(2) >= self.bumped_bytes()
    }

    /// Resets all object/data slabs in place, keeping warm capacity for small
    /// slabs while shrinking unusually large slabs. Preserves `words`.
    pub fn reset_keeping_capacity(&mut self) {
        self.slots.clear();
        if self.slots.capacity() > 16_384 {
            self.slots.shrink_to(256);
        }
        self.str_slab.clear();
        if self.str_slab.capacity() > 65_536 {
            self.str_slab.shrink_to(4_096);
        }
        self.val_slab.clear();
        if self.val_slab.capacity() > 16_384 {
            self.val_slab.shrink_to(256);
        }
        self.field_slab.clear();
        if self.field_slab.capacity() > 16_384 {
            self.field_slab.shrink_to(256);
        }
        self.map_entries_slab.clear();
        if self.map_entries_slab.capacity() > 16_384 {
            self.map_entries_slab.shrink_to(256);
        }
        self.map_index_slab.clear();
        if self.map_index_slab.capacity() > 16_384 {
            self.map_index_slab.shrink_to(256);
        }
        self.maps.clear();
        if self.maps.capacity() > 4_096 {
            self.maps.shrink_to(64);
        }
        self.ranges.clear();
        if self.ranges.capacity() > 4_096 {
            self.ranges.shrink_to(64);
        }
        self.frozen_bins.clear();
        if self.frozen_bins.capacity() > 4_096 {
            self.frozen_bins.shrink_to(64);
        }
        self.dead_bytes = 0;
    }

    #[inline]
    pub fn slot(&self, v: RedValue) -> Option<HeapSlot> {
        let idx = v.as_heap_handle()?;
        self.slots.get(idx).copied()
    }

    #[inline]
    pub fn str_slice(&self, s: ArenaSlice) -> &[u8] {
        &self.str_slab[s.start()..s.end()]
    }

    #[inline]
    pub fn val_slice(&self, s: ArenaSlice) -> &[RedValue] {
        &self.val_slab[s.start()..s.end()]
    }

    #[inline]
    pub fn field_slice(&self, s: ArenaSlice) -> &[(u32, RedValue)] {
        &self.field_slab[s.start()..s.end()]
    }

    #[inline]
    pub fn map_entries(&self, m: ArenaMap) -> &[(RedValue, RedValue)] {
        &self.map_entries_slab[m.entries.start()..m.entries.end()]
    }

    #[inline]
    pub fn map_index(&self, m: ArenaMap) -> &[u32] {
        &self.map_index_slab[m.index.start()..m.index.end()]
    }
}

/// Copies `items` contiguously into `slab` and returns an `ArenaSlice`.
pub(crate) fn alloc_slice_from<T: Copy>(
    slab: &mut Vec<T>,
    items: &[T],
) -> Result<ArenaSlice, HeapError> {
    if items.is_empty() {
        return Ok(ArenaSlice::EMPTY);
    }
    let off = u32::try_from(slab.len()).map_err(|_| HeapError::OutOfMemory)?;
    let len = u32::try_from(items.len()).map_err(|_| HeapError::OutOfMemory)?;
    let _ = slab.len().checked_add(items.len()).ok_or(HeapError::OutOfMemory)?;
    slab.extend_from_slice(items);
    Ok(ArenaSlice {
        offset: off,
        len,
        cap: len,
    })
}

/// Allocates a reserved slice of `cap` elements initialized to `zero`, with `len = 0`.
pub(crate) fn alloc_slice_reserved<T: Copy>(
    slab: &mut Vec<T>,
    cap: usize,
    zero: T,
) -> Result<ArenaSlice, HeapError> {
    if cap == 0 {
        return Ok(ArenaSlice::EMPTY);
    }
    let off = u32::try_from(slab.len()).map_err(|_| HeapError::OutOfMemory)?;
    let cap_u32 = u32::try_from(cap).map_err(|_| HeapError::OutOfMemory)?;
    let new_total = slab.len().checked_add(cap).ok_or(HeapError::OutOfMemory)?;
    slab.resize(new_total, zero);
    Ok(ArenaSlice {
        offset: off,
        len: 0,
        cap: cap_u32,
    })
}

/// Ensures `slice` has capacity for at least `slice.len + add` elements:
/// 1. In-place fast path if `len + add <= cap` (0 allocs, 0 copies).
/// 2. Tail-extension fast path if `slice` ends at `slab.len()` (0 copies, 0 dead bytes).
/// 3. Geometric growth via `copy_within` (tracks abandoned capacity in `dead_bytes`).
pub(crate) fn ensure_slice_cap<T: Copy>(
    slab: &mut Vec<T>,
    dead_bytes: &mut usize,
    slice: &mut ArenaSlice,
    add: usize,
    zero: T,
) -> Result<(), HeapError> {
    let old_len = slice.len as usize;
    let old_cap = slice.cap as usize;
    let needed = old_len.checked_add(add).ok_or(HeapError::OutOfMemory)?;
    if needed <= old_cap {
        return Ok(());
    }
    let old_off = slice.offset as usize;
    if old_cap > 0 && old_off + old_cap == slab.len() {
        let extra = needed - old_cap;
        let new_cap = old_cap.checked_add(extra).ok_or(HeapError::OutOfMemory)?;
        let new_cap_u32 = u32::try_from(new_cap).map_err(|_| HeapError::OutOfMemory)?;
        let new_total = slab.len().checked_add(extra).ok_or(HeapError::OutOfMemory)?;
        slab.resize(new_total, zero);
        slice.cap = new_cap_u32;
        return Ok(());
    }
    let doubled = old_cap.saturating_mul(2);
    let new_cap = doubled.max(needed).max(4);
    let new_cap_u32 = u32::try_from(new_cap).map_err(|_| HeapError::OutOfMemory)?;
    let new_off = slab.len();
    let new_off_u32 = u32::try_from(new_off).map_err(|_| HeapError::OutOfMemory)?;
    let new_total = new_off.checked_add(new_cap).ok_or(HeapError::OutOfMemory)?;
    slab.resize(new_total, zero);
    if old_len > 0 {
        slab.copy_within(old_off..old_off + old_len, new_off);
    }
    if old_cap > 0 {
        *dead_bytes = dead_bytes.saturating_add(old_cap.saturating_mul(size_of::<T>()));
    }
    slice.offset = new_off_u32;
    slice.cap = new_cap_u32;
    Ok(())
}

/// Truncates `slab` if `slice` sits at the tail; otherwise adds its capacity to `dead_bytes`.
pub(crate) fn abandon_slice<T>(
    slab: &mut Vec<T>,
    dead_bytes: &mut usize,
    slice: &mut ArenaSlice,
) {
    let cap = slice.cap as usize;
    if cap > 0 {
        let off = slice.offset as usize;
        if off + cap == slab.len() {
            slab.truncate(off);
        } else {
            *dead_bytes = dead_bytes.saturating_add(cap.saturating_mul(size_of::<T>()));
        }
    }
    *slice = ArenaSlice::EMPTY;
}

/// Compacts all reachable slots and live slices from `old` into a fresh `HeapArena`
/// using Cheney's two-finger BFS copy algorithm. Preserves `old.words`.
/// Map hash indices are intentionally left empty and rebuilt in a follow-up pass
/// once all keys are finalized in the new arena.
pub(crate) fn cheney_compact(old: &HeapArena, roots: &mut [RedValue]) -> HeapArena {
    let old_len = old.slots.len();
    let mut fwd = vec![u32::MAX; old_len];
    let mut new_arena = HeapArena {
        words: old.words.clone(),
        slots: Vec::with_capacity(old_len.min(256)),
        ..HeapArena::default()
    };

    fn copy_val(
        v: RedValue,
        old: &HeapArena,
        fwd: &mut [u32],
        new_arena: &mut HeapArena,
    ) -> RedValue {
        let Some(idx) = v.as_heap_handle() else {
            return v;
        };
        if idx >= old.slots.len() {
            return v;
        }
        if fwd[idx] != u32::MAX {
            return RedValue::from_heap_handle(fwd[idx]);
        }
        let new_slot = match old.slots[idx] {
            HeapSlot::Str(sl) => {
                let bytes = old.str_slice(sl);
                let new_sl = alloc_slice_from(&mut new_arena.str_slab, bytes)
                    .expect("compacted str slab fits in u32");
                HeapSlot::Str(new_sl)
            }
            HeapSlot::Array(sl) => {
                let items = old.val_slice(sl);
                let new_sl = alloc_slice_from(&mut new_arena.val_slab, items)
                    .expect("compacted val slab fits in u32");
                HeapSlot::Array(new_sl)
            }
            HeapSlot::Object { class_id, fields } => {
                let fs = old.field_slice(fields);
                let new_sl = alloc_slice_from(&mut new_arena.field_slab, fs)
                    .expect("compacted field slab fits in u32");
                HeapSlot::Object {
                    class_id,
                    fields: new_sl,
                }
            }
            HeapSlot::Closure { slot_id, env } => {
                let ev = old.val_slice(env);
                let new_sl = alloc_slice_from(&mut new_arena.val_slab, ev)
                    .expect("compacted closure env fits in u32");
                HeapSlot::Closure {
                    slot_id,
                    env: new_sl,
                }
            }
            HeapSlot::Map(mid) => {
                let om = old.maps[mid as usize];
                let entries = old.map_entries(om);
                let new_entries = alloc_slice_from(&mut new_arena.map_entries_slab, entries)
                    .expect("compacted map entries fit in u32");
                let new_mid = new_arena.maps.len() as u32;
                new_arena.maps.push(ArenaMap {
                    entries: new_entries,
                    index: ArenaSlice::EMPTY,
                    default_val: om.default_val,
                    tombstones: 0,
                });
                HeapSlot::Map(new_mid)
            }
            HeapSlot::FrozenBin(bid) => {
                let new_bid = new_arena.frozen_bins.len() as u32;
                new_arena
                    .frozen_bins
                    .push(Arc::clone(&old.frozen_bins[bid as usize]));
                HeapSlot::FrozenBin(new_bid)
            }
            HeapSlot::Float(f) => HeapSlot::Float(f),
            HeapSlot::Range(rid) => {
                let new_rid = new_arena.ranges.len() as u32;
                new_arena.ranges.push(old.ranges[rid as usize]);
                HeapSlot::Range(new_rid)
            }
            HeapSlot::Regex { pattern, flags } => {
                let pat = old.str_slice(pattern);
                let new_pat = alloc_slice_from(&mut new_arena.str_slab, pat)
                    .expect("compacted regex pattern fits in u32");
                HeapSlot::Regex {
                    pattern: new_pat,
                    flags,
                }
            }
        };
        let new_idx = new_arena.slots.len() as u32;
        fwd[idx] = new_idx;
        new_arena.slots.push(new_slot);
        RedValue::from_heap_handle(new_idx)
    }

    for root in roots.iter_mut() {
        *root = copy_val(*root, old, &mut fwd, &mut new_arena);
    }

    let mut scan = 0usize;
    while scan < new_arena.slots.len() {
        match new_arena.slots[scan] {
            HeapSlot::Array(sl) | HeapSlot::Closure { env: sl, .. } => {
                let start = sl.start();
                let end = sl.end();
                for pos in start..end {
                    let v = new_arena.val_slab[pos];
                    let nv = copy_val(v, old, &mut fwd, &mut new_arena);
                    new_arena.val_slab[pos] = nv;
                }
            }
            HeapSlot::Object { fields, .. } => {
                let start = fields.start();
                let end = fields.end();
                for pos in start..end {
                    let v = new_arena.field_slab[pos].1;
                    let nv = copy_val(v, old, &mut fwd, &mut new_arena);
                    new_arena.field_slab[pos].1 = nv;
                }
            }
            HeapSlot::Map(mid) => {
                let m = new_arena.maps[mid as usize];
                let start = m.entries.start();
                let end = m.entries.end();
                for pos in start..end {
                    let (k, v) = new_arena.map_entries_slab[pos];
                    let nk = copy_val(k, old, &mut fwd, &mut new_arena);
                    let nv = copy_val(v, old, &mut fwd, &mut new_arena);
                    new_arena.map_entries_slab[pos] = (nk, nv);
                }
                let nd = copy_val(m.default_val, old, &mut fwd, &mut new_arena);
                new_arena.maps[mid as usize].default_val = nd;
            }
            HeapSlot::Str(_)
            | HeapSlot::FrozenBin(_)
            | HeapSlot::Float(_)
            | HeapSlot::Range(_)
            | HeapSlot::Regex { .. } => {}
        }
        scan += 1;
    }

    new_arena
}

/// Same as `cheney_compact`, except it takes ownership of `old` to avoid cloning `old.words`.
pub(crate) fn cheney_compact_owned(mut old: HeapArena, roots: &mut [RedValue]) -> HeapArena {
    let words = std::mem::take(&mut old.words);
    let mut new_arena = cheney_compact(&old, roots);
    new_arena.words = words;
    new_arena
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ActorHeap;

    #[test]
    fn immediate_gc_reset_keeps_small_slab_capacity() {
        let mut heap = ActorHeap::new();
        for i in 0..32 {
            let _ = heap.alloc_str(format!("hello_{i}")).unwrap();
        }
        let str_cap_before = heap.arena.as_ref().unwrap().str_slab.capacity();
        let slots_cap_before = heap.arena.as_ref().unwrap().slots.capacity();
        assert!(str_cap_before > 0);
        assert!(slots_cap_before > 0);

        let (nr, reclaimed) = heap.collect_garbage(RedValue::from_int(7));
        assert_eq!(nr, RedValue::from_int(7));
        assert_eq!(reclaimed, 32);
        assert_eq!(heap.object_count(), 0);
        assert_eq!(heap.arena_bytes(), 0);
        assert_eq!(heap.arena_dead_bytes(), 0);

        let arena = heap.arena.as_ref().unwrap();
        assert_eq!(arena.str_slab.capacity(), str_cap_before);
        assert_eq!(arena.slots.capacity(), slots_cap_before);
    }

    #[test]
    fn non_tail_growth_tracks_dead_bytes_and_tail_growth_does_not() {
        let mut heap = ActorHeap::new();
        let s1 = heap.alloc_str("aaaa").unwrap();
        let tail_s = heap.alloc_str("bbbb").unwrap();
        let tail_add = heap.alloc_str("cccc").unwrap();
        // `tail_add` is at the tail -> growing `tail_add` extends in place (0 dead bytes).
        heap.str_push(tail_add, s1).unwrap();
        assert_eq!(heap.arena_dead_bytes(), 0);

        // `s1` is NOT at the tail -> growing `s1` copies via copy_within and records dead bytes.
        heap.str_push(s1, tail_s).unwrap();
        assert_eq!(heap.arena_dead_bytes(), 4);
    }
}
