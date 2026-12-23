mod arena;

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Arc, OnceLock, RwLock};

use arena::{
    abandon_slice, alloc_slice_from, alloc_slice_reserved, cheney_compact_owned, ensure_slice_cap,
    ArenaMap, ArenaSlice, HeapArena, HeapSlot,
};

pub const RED_FALSE: i64 = 0x00;
pub const RED_NIL: i64 = 0x04;
pub const RED_TRUE: i64 = 0x14;
pub const RED_UNDEF: i64 = 0x24;
const RED_FLONUM_POS_ZERO: i64 = 0x08;
const RED_FLONUM_NEG_ZERO: i64 = 0x10;

pub const RED_TYPE_NIL: i64 = 0;
pub const RED_TYPE_BOOL: i64 = 1;
pub const RED_TYPE_INT: i64 = 2;
pub const RED_TYPE_FLOAT: i64 = 3;
pub const RED_TYPE_SYM: i64 = 4;
pub const RED_TYPE_PID: i64 = 5;
pub const RED_TYPE_STR: i64 = 6;
pub const RED_TYPE_FROZEN_BIN: i64 = 7;
pub const RED_TYPE_ARRAY: i64 = 8;
pub const RED_TYPE_MAP: i64 = 9;
pub const RED_TYPE_OBJECT: i64 = 10;
pub const RED_TYPE_CLOSURE: i64 = 11;
pub const RED_TYPE_RANGE: i64 = 12;
pub const RED_TYPE_REGEX: i64 = 13;

pub const DEFAULT_MAX_ACTOR_OBJECTS: usize = 2_097_152;
pub const DEFAULT_MAX_ACTOR_WORDS: usize = 65_536;
const MAX_VALUE_DEPTH: usize = 64;

/// Tagged 64-bit universal value shared by `RedActor` and `Red IR`.
///
/// Tag encoding (preserves MRI 4.0 immediate layout):
/// - `...1`   : 63-bit signed Fixnum (`(n << 1) | 1`)
/// - `0x00`   : `false`
/// - `0x04`   : `nil`
/// - `0x14`   : `true`
/// - `0x24`   : `undef`
/// - `...000` (`v != 0`): 64-bit zero-precision-loss immediate Flonum (`+0.0 = 0x08`, `-0.0 = 0x10`, or `[sign:1][exp8:8][mantissa:52][000:3]`)
/// - `...010` : per-actor heap handle (`(idx << 3) | 0x2`)
/// - `...000110`: interned global symbol (`(sym_id << 6) | 0x06`)
/// - `...001110`: actor PID immediate (`(pid << 6) | 0x0E`)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RedValue(pub i64);

impl RedValue {
    #[inline]
    pub const fn nil() -> Self {
        Self(RED_NIL)
    }

    #[inline]
    pub const fn from_bool(b: bool) -> Self {
        Self(if b { RED_TRUE } else { RED_FALSE })
    }

    #[inline]
    pub const fn from_int(n: i64) -> Self {
        Self(((n as u64) << 1) as i64 | 1)
    }

    #[inline]
    pub const fn from_heap_handle(idx: u32) -> Self {
        Self(((idx as u64) << 3) as i64 | 0x2)
    }

    #[inline]
    pub const fn from_symbol(sym_id: u32) -> Self {
        Self(((sym_id as u64) << 6) as i64 | 0x06)
    }

    #[inline]
    pub const fn from_pid(pid: u64) -> Self {
        Self(((pid) << 6) as i64 | 0x0E)
    }

    #[inline]
    pub const fn is_nil(self) -> bool {
        self.0 == RED_NIL
    }

    #[inline]
    pub const fn is_bool(self) -> bool {
        self.0 == RED_FALSE || self.0 == RED_TRUE
    }

    #[inline]
    pub const fn is_int(self) -> bool {
        (self.0 & 1) == 1
    }

    #[inline]
    pub const fn as_int(self) -> Option<i64> {
        if self.is_int() {
            Some(self.0 >> 1)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_heap_handle(self) -> bool {
        (self.0 & 0x7) == 0x2
    }

    #[inline]
    pub const fn as_heap_handle(self) -> Option<usize> {
        if self.is_heap_handle() {
            Some(((self.0 as u64) >> 3) as usize)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_symbol(self) -> bool {
        (self.0 & 0x3F) == 0x06
    }

    #[inline]
    pub const fn as_symbol(self) -> Option<u32> {
        if self.is_symbol() {
            Some(((self.0 as u64) >> 6) as u32)
        } else {
            None
        }
    }

    #[inline]
    pub const fn is_pid(self) -> bool {
        (self.0 & 0x3F) == 0x0E
    }

    #[inline]
    pub const fn as_pid(self) -> Option<u64> {
        if self.is_pid() {
            Some((self.0 as u64) >> 6)
        } else {
            None
        }
    }

    /// MRI truthiness: only `false` (`0x00`) and `nil` (`0x04`) are falsy.
    #[inline]
    pub const fn is_ruby_truthy(self) -> bool {
        (self.0 & !0x04) != 0
    }

    #[inline]
    pub fn from_flonum(f: f64) -> Option<Self> {
        let bits = f.to_bits();
        if bits == 0 {
            return Some(Self(RED_FLONUM_POS_ZERO));
        }
        if bits == 0x8000_0000_0000_0000 {
            return Some(Self(RED_FLONUM_NEG_ZERO));
        }
        let exp = (bits >> 52) & 0x7FF;
        if !(0x380..=0x47E).contains(&exp) {
            return None;
        }
        let biased8 = exp - 0x380 + 1;
        let sign = bits >> 63;
        let mant = bits & ((1u64 << 52) - 1);
        Some(Self(((sign << 63) | (biased8 << 55) | (mant << 3)) as i64))
    }

    #[inline]
    pub fn as_flonum(self) -> Option<f64> {
        if (self.0 & 0x7) != 0 || self.0 == 0 {
            return None;
        }
        if self.0 == RED_FLONUM_POS_ZERO {
            return Some(0.0);
        }
        if self.0 == RED_FLONUM_NEG_ZERO {
            return Some(-0.0);
        }
        let u = self.0 as u64;
        let biased8 = (u >> 55) & 0xFF;
        if biased8 == 0 {
            return None;
        }
        let sign = u >> 63;
        let exp = biased8 - 1 + 0x380;
        let mant = (u >> 3) & ((1u64 << 52) - 1);
        Some(f64::from_bits((sign << 63) | (exp << 52) | mant))
    }

    #[inline]
    pub fn is_flonum(self) -> bool {
        self.as_flonum().is_some()
    }
}

#[derive(Default)]
struct SymbolInterner {
    by_name: HashMap<String, u32>,
    names: Vec<String>,
}

static SYMBOLS: OnceLock<RwLock<SymbolInterner>> = OnceLock::new();

fn symbols() -> &'static RwLock<SymbolInterner> {
    SYMBOLS.get_or_init(|| RwLock::new(SymbolInterner::default()))
}

pub fn intern_symbol(name: &str) -> u32 {
    {
        let r = symbols().read().unwrap();
        if let Some(&id) = r.by_name.get(name) {
            return id;
        }
    }
    let mut w = symbols().write().unwrap();
    if let Some(&id) = w.by_name.get(name) {
        return id;
    }
    let id = w.names.len() as u32;
    w.names.push(name.to_string());
    w.by_name.insert(name.to_string(), id);
    id
}

pub fn symbol_name(id: u32) -> Option<String> {
    symbols().read().unwrap().names.get(id as usize).cloned()
}

#[derive(Default)]
struct ShapeRegistry {
    by_syms: HashMap<Vec<u32>, u32>,
    shapes: Vec<Arc<[u32]>>,
}

static SHAPES: OnceLock<RwLock<ShapeRegistry>> = OnceLock::new();

fn shapes() -> &'static RwLock<ShapeRegistry> {
    SHAPES.get_or_init(|| {
        let mut reg = ShapeRegistry::default();
        let empty: Arc<[u32]> = Arc::from([]);
        reg.by_syms.insert(Vec::new(), 0);
        reg.shapes.push(empty);
        RwLock::new(reg)
    })
}

pub fn intern_shape(field_syms: &[u32]) -> u32 {
    {
        let r = shapes().read().unwrap();
        if let Some(&id) = r.by_syms.get(field_syms) {
            return id;
        }
    }
    let mut w = shapes().write().unwrap();
    if let Some(&id) = w.by_syms.get(field_syms) {
        return id;
    }
    let id = w.shapes.len() as u32;
    let arc: Arc<[u32]> = Arc::from(field_syms);
    w.shapes.push(arc);
    w.by_syms.insert(field_syms.to_vec(), id);
    id
}

pub fn shape_fields(shape_id: u32) -> Arc<[u32]> {
    shapes()
        .read()
        .unwrap()
        .shapes
        .get(shape_id as usize)
        .cloned()
        .unwrap_or_else(|| Arc::from([]))
}

static CLASS_ANCESTORS: OnceLock<RwLock<HashMap<u32, Vec<u32>>>> = OnceLock::new();

fn class_ancestors_map() -> &'static RwLock<HashMap<u32, Vec<u32>>> {
    CLASS_ANCESTORS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn register_class_ancestors(class_sym: u32, ancestor_syms: Vec<u32>) {
    class_ancestors_map()
        .write()
        .unwrap()
        .insert(class_sym, ancestor_syms);
}

static CLASS_SHAPES: OnceLock<RwLock<HashMap<u32, u32>>> = OnceLock::new();

fn class_shapes_map() -> &'static RwLock<HashMap<u32, u32>> {
    CLASS_SHAPES.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn register_class_shape(class_sym: u32, shape_id: u32) {
    class_shapes_map()
        .write()
        .unwrap()
        .insert(class_sym, shape_id);
}

pub fn class_shape(class_sym: u32) -> Option<u32> {
    class_shapes_map().read().unwrap().get(&class_sym).copied()
}

pub fn class_has_ancestor(class_sym: u32, target_sym: u32) -> bool {
    if class_sym == target_sym {
        return true;
    }
    let map = class_ancestors_map().read().unwrap();
    map.get(&class_sym)
        .is_some_and(|anc| anc.contains(&target_sym))
}

pub fn snapshot_symbols() -> Vec<String> {
    symbols().read().unwrap().names.clone()
}

pub fn snapshot_shapes() -> Vec<Vec<u32>> {
    shapes()
        .read()
        .unwrap()
        .shapes
        .iter()
        .map(|s| s.to_vec())
        .collect()
}

pub fn snapshot_class_ancestors_named() -> Vec<(String, Vec<String>)> {
    let syms = symbols().read().unwrap();
    let map = class_ancestors_map().read().unwrap();
    let mut out: Vec<(String, Vec<String>)> = map
        .iter()
        .filter_map(|(&cls_id, anc_ids)| {
            let cls_name = syms.names.get(cls_id as usize)?.clone();
            let ancs = anc_ids
                .iter()
                .filter_map(|&aid| syms.names.get(aid as usize).cloned())
                .collect();
            Some((cls_name, ancs))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Restores manifest symbols, shapes, and class ancestors in exact ID order.
/// Returns `false` (without panicking) if any symbol or shape ID conflicts with
/// already-interned global state in the current process.
pub fn restore_manifest_runtime_state(
    manifest_symbols: &[String],
    manifest_shapes: &[Vec<u32>],
    manifest_ancestors: &[(String, Vec<String>)],
) -> bool {
    for (expected_id, name) in manifest_symbols.iter().enumerate() {
        if intern_symbol(name) != expected_id as u32 {
            return false;
        }
    }
    for (expected_id, field_syms) in manifest_shapes.iter().enumerate() {
        if intern_shape(field_syms) != expected_id as u32 {
            return false;
        }
    }
    for (cls_name, anc_names) in manifest_ancestors {
        let cls_sym = intern_symbol(cls_name);
        let anc_syms: Vec<u32> = anc_names.iter().map(|a| intern_symbol(a)).collect();
        register_class_ancestors(cls_sym, anc_syms);
    }
    true
}

const RED_MAP_INDEX_THRESHOLD: usize = 8;
const RED_MAP_TOMBSTONE: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub struct RedMap {
    pub entries: Vec<(RedValue, RedValue)>,
    pub default_val: RedValue,
}

impl Default for RedMap {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            default_val: RedValue::nil(),
        }
    }
}

impl RedMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_entries(entries: Vec<(RedValue, RedValue)>) -> Self {
        Self {
            entries,
            default_val: RedValue::nil(),
        }
    }

    pub fn with_default(entries: Vec<(RedValue, RedValue)>, default_val: RedValue) -> Self {
        Self {
            entries,
            default_val,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl PartialEq for RedMap {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeapError {
    OutOfMemory,
    InvalidHandle,
    TypeMismatch,
    ImmutableObject,
    IndexOutOfBounds,
    MaxDepthExceeded,
    DivideByZero,
}

/// Owned snapshot / compatibility representation of a heap object.
/// Internal storage inside `ActorHeap` uses `HeapArena` + `Copy` `HeapSlot` slabs.
#[derive(Clone, Debug, PartialEq)]
pub enum HeapObject {
    Str(String),
    FrozenBin(Arc<[u8]>),
    Float(f64),
    Array(Vec<RedValue>),
    Map(RedMap),
    Object {
        class_id: u32,
        fields: Vec<(u32, RedValue)>,
    },
    Closure {
        slot_id: u32,
        env: Vec<RedValue>,
    },
    Range {
        start: i64,
        end: i64,
        exclusive: bool,
    },
    Regex {
        pattern: String,
        flags: u8,
    },
}

/// Share-nothing mailbox transfer representation:
/// - Immediates cross with zero allocation (`DetachedValue::Imm`)
/// - `FrozenBin` crosses via `Arc::clone` (BEAM zero-copy refc binary)
/// - Mutable `Str`/`Array`/`Map`/`Object` deep-copy cleanly into the receiver's heap
#[derive(Clone, Debug, PartialEq)]
pub enum DetachedValue {
    Imm(i64),
    Float(f64),
    Str(String),
    FrozenBin(Arc<[u8]>),
    Array(Vec<DetachedValue>),
    Map(Vec<(DetachedValue, DetachedValue)>),
    MapWithDefault {
        entries: Vec<(DetachedValue, DetachedValue)>,
        default_val: Box<DetachedValue>,
    },
    Object {
        class_id: u32,
        fields: Vec<(u32, DetachedValue)>,
    },
    Closure {
        slot_id: u32,
        env: Vec<DetachedValue>,
    },
    Range {
        start: i64,
        end: i64,
        exclusive: bool,
    },
    Regex {
        pattern: String,
        flags: u8,
    },
}

fn format_regex(pattern: &str, flags: u8) -> String {
    let f = crate::regex_engine::flags_to_string(flags);
    format!("/{pattern}/{f}")
}

fn format_ruby_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 {
        format!("{f:.1}")
    } else {
        f.to_string()
    }
}

impl DetachedValue {
    pub fn display_string(&self) -> String {
        match self {
            DetachedValue::Imm(raw) => ActorHeap::new().format_value(RedValue(*raw)),
            DetachedValue::Float(f) => format_ruby_float(*f),
            DetachedValue::Str(s) => s.clone(),
            DetachedValue::FrozenBin(b) => String::from_utf8_lossy(b).into_owned(),
            DetachedValue::Array(items) => {
                let parts: Vec<String> = items.iter().map(|i| i.display_string()).collect();
                format!("[{}]", parts.join(", "))
            }
            DetachedValue::Map(entries) | DetachedValue::MapWithDefault { entries, .. } => {
                let parts: Vec<String> = entries
                    .iter()
                    .map(|(k, v)| format!("{}=>{}", k.display_string(), v.display_string()))
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            DetachedValue::Object { class_id, .. } => {
                let cname = symbol_name(*class_id).unwrap_or_else(|| format!("Class#{class_id}"));
                format!("#<{cname}>")
            }
            DetachedValue::Closure { slot_id, .. } => {
                format!("#<Proc:slot#{slot_id}>")
            }
            DetachedValue::Range {
                start,
                end,
                exclusive,
            } => {
                if *exclusive {
                    format!("{start}...{end}")
                } else {
                    format!("{start}..{end}")
                }
            }
            DetachedValue::Regex { pattern, flags } => format_regex(pattern, *flags),
        }
    }
}

/// Private share-nothing heap owned exclusively by one actor.
/// Lazily allocates its boxed `HeapArena` on first allocation so idle actors
/// occupy 16 bytes with 0 bytes of heap memory.
#[derive(Clone, Debug)]
pub struct ActorHeap {
    pub(crate) arena: Option<Box<HeapArena>>,
    max_objects: usize,
}

const _: () = assert!(size_of::<ActorHeap>() == 16);

impl Default for ActorHeap {
    fn default() -> Self {
        Self {
            arena: None,
            max_objects: DEFAULT_MAX_ACTOR_OBJECTS,
        }
    }
}

impl ActorHeap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_objects(max_objects: usize) -> Self {
        Self {
            arena: None,
            max_objects: max_objects.max(1),
        }
    }

    #[inline]
    fn arena_mut(&mut self) -> &mut HeapArena {
        self.arena
            .get_or_insert_with(|| Box::new(HeapArena::default()))
    }

    #[inline]
    fn slot(&self, v: RedValue) -> Option<HeapSlot> {
        self.arena.as_deref()?.slot(v)
    }

    pub fn max_objects(&self) -> usize {
        self.max_objects
    }

    pub fn set_max_objects(&mut self, max_objects: usize) {
        self.max_objects = max_objects.max(1);
    }

    /// O(1) bulk drop of the entire arena.
    pub fn clear(&mut self) {
        self.arena = None;
    }

    #[inline]
    pub fn object_count(&self) -> usize {
        self.arena.as_deref().map_or(0, |a| a.slots.len())
    }

    #[inline]
    pub fn word_count(&self) -> usize {
        self.arena.as_deref().map_or(0, |a| a.words.len())
    }

    #[inline]
    pub fn arena_bytes(&self) -> usize {
        self.arena.as_deref().map_or(0, |a| a.bumped_bytes())
    }

    #[inline]
    pub fn arena_dead_bytes(&self) -> usize {
        self.arena.as_deref().map_or(0, |a| a.dead_bytes)
    }

    #[inline]
    pub fn needs_compaction(&self) -> bool {
        self.arena.as_deref().is_some_and(|a| a.needs_compaction())
    }

    #[inline]
    pub fn contains(&self, v: RedValue) -> bool {
        self.slot(v).is_some()
    }

    #[inline]
    pub fn is_str_or_bin(&self, v: RedValue) -> bool {
        matches!(
            self.slot(v),
            Some(HeapSlot::Str(_) | HeapSlot::FrozenBin(_))
        )
    }

    #[inline]
    pub fn is_array(&self, v: RedValue) -> bool {
        matches!(self.slot(v), Some(HeapSlot::Array(_)))
    }

    #[inline]
    pub fn is_closure(&self, v: RedValue) -> bool {
        matches!(self.slot(v), Some(HeapSlot::Closure { .. }))
    }

    #[inline]
    pub fn is_map(&self, v: RedValue) -> bool {
        matches!(self.slot(v), Some(HeapSlot::Map(_)))
    }

    #[inline]
    pub fn array_slice(&self, v: RedValue) -> Option<&[RedValue]> {
        let arena = self.arena.as_deref()?;
        match arena.slot(v)? {
            HeapSlot::Array(sl) => Some(arena.val_slice(sl)),
            _ => None,
        }
    }

    #[inline]
    pub fn frozen_bin_arc(&self, v: RedValue) -> Option<Arc<[u8]>> {
        let arena = self.arena.as_deref()?;
        match arena.slot(v)? {
            HeapSlot::FrozenBin(bid) => arena.frozen_bins.get(bid as usize).cloned(),
            _ => None,
        }
    }

    #[inline]
    pub fn obj_fields(&self, v: RedValue) -> Option<&[(u32, RedValue)]> {
        let arena = self.arena.as_deref()?;
        match arena.slot(v)? {
            HeapSlot::Object { fields, .. } => Some(arena.field_slice(fields)),
            _ => None,
        }
    }

    pub fn alloc_words(&mut self, count: usize) -> Option<usize> {
        let arena = self.arena_mut();
        let cur = arena.words.len();
        let new_len = cur.checked_add(count)?;
        if new_len > DEFAULT_MAX_ACTOR_WORDS {
            return None;
        }
        arena.words.resize(new_len, 0);
        Some(cur)
    }

    pub fn load_word(&self, offset: usize) -> Option<i64> {
        self.arena.as_deref()?.words.get(offset).copied()
    }

    pub fn store_word(&mut self, offset: usize, val: i64) -> Option<i64> {
        let slot = self.arena.as_deref_mut()?.words.get_mut(offset)?;
        *slot = val;
        Some(val)
    }

    #[inline]
    fn check_slot_cap(&self) -> Result<(), HeapError> {
        if self.object_count() >= self.max_objects {
            Err(HeapError::OutOfMemory)
        } else {
            Ok(())
        }
    }

    #[inline]
    fn push_slot(arena: &mut HeapArena, slot: HeapSlot) -> Result<RedValue, HeapError> {
        let idx = u32::try_from(arena.slots.len()).map_err(|_| HeapError::OutOfMemory)?;
        arena.slots.push(slot);
        Ok(RedValue::from_heap_handle(idx))
    }

    pub fn alloc_str(&mut self, s: impl AsRef<str>) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let bytes = s.as_ref().as_bytes();
        let arena = self.arena_mut();
        let sl = alloc_slice_from(&mut arena.str_slab, bytes)?;
        Self::push_slot(arena, HeapSlot::Str(sl))
    }

    pub fn alloc_frozen_bin(&mut self, bytes: Arc<[u8]>) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        let bid = u32::try_from(arena.frozen_bins.len()).map_err(|_| HeapError::OutOfMemory)?;
        arena.frozen_bins.push(bytes);
        Self::push_slot(arena, HeapSlot::FrozenBin(bid))
    }

    pub fn alloc_float(&mut self, f: f64) -> Result<RedValue, HeapError> {
        if let Some(rv) = RedValue::from_flonum(f) {
            return Ok(rv);
        }
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        Self::push_slot(arena, HeapSlot::Float(f))
    }

    pub fn alloc_array(&mut self, items: impl AsRef<[RedValue]>) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let slice = items.as_ref();
        let arena = self.arena_mut();
        let sl = alloc_slice_from(&mut arena.val_slab, slice)?;
        Self::push_slot(arena, HeapSlot::Array(sl))
    }

    pub fn alloc_map(&mut self, entries: Vec<(RedValue, RedValue)>) -> Result<RedValue, HeapError> {
        self.alloc_map_with_default(entries, RedValue::nil())
    }

    pub fn alloc_map_with_default(
        &mut self,
        entries: Vec<(RedValue, RedValue)>,
        default_val: RedValue,
    ) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let need_index = entries.len() > RED_MAP_INDEX_THRESHOLD;
        let hashes: Vec<u64> = if need_index {
            entries.iter().map(|&(k, _)| self.hash_value(k)).collect()
        } else {
            Vec::new()
        };
        let arena = self.arena_mut();
        let entries_sl = alloc_slice_from(&mut arena.map_entries_slab, &entries)?;
        let index_sl = if need_index {
            let cap = (entries.len() * 2).max(16).next_power_of_two();
            let mut sl = alloc_slice_reserved(&mut arena.map_index_slab, cap, 0)?;
            sl.len = sl.cap;
            let base = sl.start();
            let mask = cap - 1;
            for (pos, &h) in hashes.iter().enumerate() {
                let mut probe = (h as usize) & mask;
                while arena.map_index_slab[base + probe] != 0 {
                    probe = (probe + 1) & mask;
                }
                arena.map_index_slab[base + probe] = (pos as u32) + 1;
            }
            sl
        } else {
            ArenaSlice::EMPTY
        };
        let mid = u32::try_from(arena.maps.len()).map_err(|_| HeapError::OutOfMemory)?;
        arena.maps.push(ArenaMap {
            entries: entries_sl,
            index: index_sl,
            default_val,
            tombstones: 0,
        });
        Self::push_slot(arena, HeapSlot::Map(mid))
    }

    pub fn alloc_object(&mut self, class_id: u32) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        Self::push_slot(
            arena,
            HeapSlot::Object {
                class_id,
                fields: ArenaSlice::EMPTY,
            },
        )
    }

    pub fn alloc_object_with_shape(
        &mut self,
        class_id: u32,
        shape_id: u32,
    ) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let field_syms = shape_fields(shape_id);
        let count = field_syms.len();
        let arena = self.arena_mut();
        let mut fields = if count > 0 {
            let sl = alloc_slice_reserved(
                &mut arena.field_slab,
                count,
                (0, RedValue(RED_UNDEF)),
            )?;
            let base = sl.start();
            for (i, &sym) in field_syms.iter().enumerate() {
                arena.field_slab[base + i] = (sym, RedValue(RED_UNDEF));
            }
            sl
        } else {
            ArenaSlice::EMPTY
        };
        fields.len = u32::try_from(count).map_err(|_| HeapError::OutOfMemory)?;
        Self::push_slot(arena, HeapSlot::Object { class_id, fields })
    }

    pub fn alloc_closure(
        &mut self,
        slot_id: u32,
        env: impl AsRef<[RedValue]>,
    ) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let slice = env.as_ref();
        let arena = self.arena_mut();
        let sl = alloc_slice_from(&mut arena.val_slab, slice)?;
        Self::push_slot(arena, HeapSlot::Closure { slot_id, env: sl })
    }

    pub fn alloc_range(
        &mut self,
        start: i64,
        end: i64,
        exclusive: bool,
    ) -> Result<RedValue, HeapError> {
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        let rid = u32::try_from(arena.ranges.len()).map_err(|_| HeapError::OutOfMemory)?;
        arena.ranges.push((start, end, exclusive));
        Self::push_slot(arena, HeapSlot::Range(rid))
    }

    pub fn alloc_regex(&mut self, pattern: String, flags: u8) -> Result<RedValue, HeapError> {
        crate::regex_engine::Regex::compile(&pattern, flags).map_err(|_| HeapError::TypeMismatch)?;
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        let pat_sl = alloc_slice_from(&mut arena.str_slab, pattern.as_bytes())?;
        Self::push_slot(
            arena,
            HeapSlot::Regex {
                pattern: pat_sl,
                flags,
            },
        )
    }

    pub fn regex_parts(&self, v: RedValue) -> Option<(&str, u8)> {
        let arena = self.arena.as_deref()?;
        match arena.slot(v)? {
            HeapSlot::Regex { pattern, flags } => {
                let s = core::str::from_utf8(arena.str_slice(pattern)).ok()?;
                Some((s, flags))
            }
            _ => None,
        }
    }

    pub fn regex_source(&mut self, v: RedValue) -> Result<RedValue, HeapError> {
        let Some((pat, _)) = self.regex_parts(v) else {
            return Err(HeapError::TypeMismatch);
        };
        let s = pat.to_string();
        self.alloc_str(s)
    }

    fn resolve_str_and_regex(
        &self,
        lhs: RedValue,
        rhs: RedValue,
    ) -> Result<(String, String, u8), HeapError> {
        if let Some((pat, flags)) = self.regex_parts(rhs) {
            let s = self.str_bytes(lhs)?.to_string();
            Ok((s, pat.to_string(), flags))
        } else if let Some((pat, flags)) = self.regex_parts(lhs) {
            let s = self.str_bytes(rhs)?.to_string();
            Ok((s, pat.to_string(), flags))
        } else {
            Err(HeapError::TypeMismatch)
        }
    }

    pub fn regex_match_index(&self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if lhs.is_nil() || rhs.is_nil() {
            return Ok(RedValue::nil());
        }
        let (s, pat, flags) = self.resolve_str_and_regex(lhs, rhs)?;
        let re =
            crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        match re.find(&s).map_err(|_| HeapError::TypeMismatch)? {
            Some(m) => {
                let char_idx = s[..m.full.0].chars().count() as i64;
                Ok(RedValue::from_int(char_idx))
            }
            None => Ok(RedValue::nil()),
        }
    }

    pub fn regex_match_bool(&self, lhs: RedValue, rhs: RedValue) -> Result<bool, HeapError> {
        if lhs.is_nil() || rhs.is_nil() {
            return Ok(false);
        }
        let (s, pat, flags) = self.resolve_str_and_regex(lhs, rhs)?;
        let re =
            crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        Ok(re.find(&s).map_err(|_| HeapError::TypeMismatch)?.is_some())
    }

    pub fn regex_match_array(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if lhs.is_nil() || rhs.is_nil() {
            return Ok(RedValue::nil());
        }
        let (s, pat, flags) = self.resolve_str_and_regex(lhs, rhs)?;
        let re =
            crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        let Some(m) = re.find(&s).map_err(|_| HeapError::TypeMismatch)? else {
            return Ok(RedValue::nil());
        };
        let mut items = Vec::with_capacity(1 + m.captures.len());
        items.push(self.alloc_str(&s[m.full.0..m.full.1])?);
        for cap in m.captures {
            match cap {
                Some((a, b)) => items.push(self.alloc_str(&s[a..b])?),
                None => items.push(RedValue::nil()),
            }
        }
        self.alloc_array(items)
    }

    pub fn regex_scan(&mut self, s_val: RedValue, re_val: RedValue) -> Result<RedValue, HeapError> {
        let s = self.str_bytes(s_val)?.to_string();
        let (pat, flags) = if let Some((p, f)) = self.regex_parts(re_val) {
            (p.to_string(), f)
        } else {
            return Err(HeapError::TypeMismatch);
        };
        let re =
            crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        let matches = re.scan(&s).map_err(|_| HeapError::TypeMismatch)?;
        let has_caps = re.num_captures() > 0;
        let mut out = Vec::with_capacity(matches.len());
        for m in matches {
            if has_caps {
                let mut caps = Vec::with_capacity(m.captures.len());
                for c in m.captures {
                    match c {
                        Some((a, b)) => caps.push(self.alloc_str(&s[a..b])?),
                        None => caps.push(RedValue::nil()),
                    }
                }
                out.push(self.alloc_array(caps)?);
            } else {
                out.push(self.alloc_str(&s[m.full.0..m.full.1])?);
            }
        }
        self.alloc_array(out)
    }

    pub fn regex_or_str_sub(
        &mut self,
        s_val: RedValue,
        pat_val: RedValue,
        rep_val: RedValue,
        global: bool,
    ) -> Result<RedValue, HeapError> {
        let s = self.str_bytes(s_val)?.to_string();
        let rep = self.str_bytes(rep_val)?.to_string();
        if let Some((pat, flags)) = self.regex_parts(pat_val) {
            let pat = pat.to_string();
            let re = crate::regex_engine::Regex::compile(&pat, flags)
                .map_err(|_| HeapError::TypeMismatch)?;
            let out = if global {
                re.replace_all(&s, &rep)
            } else {
                re.replace_first(&s, &rep)
            }
            .map_err(|_| HeapError::TypeMismatch)?;
            self.alloc_str(out)
        } else {
            let pat = self.str_bytes(pat_val)?.to_string();
            let out = if pat.is_empty() {
                s
            } else if global {
                s.replace(&pat, &rep)
            } else {
                s.replacen(&pat, &rep, 1)
            };
            self.alloc_str(out)
        }
    }

    pub fn map_merge_into(&mut self, dst: RedValue, src: RedValue) -> Result<RedValue, HeapError> {
        let entries: Vec<(RedValue, RedValue)> = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            match arena.slot(src) {
                Some(HeapSlot::Map(mid)) => arena.map_entries(arena.maps[mid as usize]).to_vec(),
                _ => return Err(HeapError::TypeMismatch),
            }
        };
        for (k, v) in entries {
            self.map_set(dst, k, v)?;
        }
        Ok(dst)
    }

    pub fn array_items_cloned(&self, v: RedValue) -> Result<Vec<RedValue>, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::TypeMismatch)?;
        match arena.slot(v) {
            Some(HeapSlot::Array(sl)) => Ok(arena.val_slice(sl).to_vec()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn range_len(&self, v: RedValue) -> Result<usize, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::TypeMismatch)?;
        let Some(HeapSlot::Range(rid)) = arena.slot(v) else {
            return Err(HeapError::TypeMismatch);
        };
        let (start, end, exclusive) = arena.ranges[rid as usize];
        let span = (end as i128) - (start as i128);
        let len = if exclusive {
            if span > 0 {
                span
            } else {
                0
            }
        } else if span >= 0 {
            span + 1
        } else {
            0
        };
        usize::try_from(len).map_err(|_| HeapError::OutOfMemory)
    }

    pub fn range_to_a(&mut self, v: RedValue) -> Result<RedValue, HeapError> {
        let slot = self.slot(v).ok_or(HeapError::InvalidHandle)?;
        match slot {
            HeapSlot::Array(sl) => {
                self.check_slot_cap()?;
                let arena = self.arena_mut();
                let new_sl = if sl.len == 0 {
                    ArenaSlice::EMPTY
                } else {
                    let new_off = arena.val_slab.len();
                    let new_off_u32 = u32::try_from(new_off).map_err(|_| HeapError::OutOfMemory)?;
                    let new_total = new_off
                        .checked_add(sl.len as usize)
                        .ok_or(HeapError::OutOfMemory)?;
                    arena.val_slab.resize(new_total, RedValue::nil());
                    arena.val_slab.copy_within(sl.start()..sl.end(), new_off);
                    ArenaSlice {
                        offset: new_off_u32,
                        len: sl.len,
                        cap: sl.len,
                    }
                };
                Self::push_slot(arena, HeapSlot::Array(new_sl))
            }
            HeapSlot::Range(rid) => {
                let (start, end, excl) = self.arena.as_deref().unwrap().ranges[rid as usize];
                let s = start as i128;
                let e = end as i128;
                let count = if excl {
                    (e - s).max(0)
                } else {
                    (e - s + 1).max(0)
                };
                if count > self.max_objects as i128 {
                    return Err(HeapError::OutOfMemory);
                }
                self.check_slot_cap()?;
                let n = count as usize;
                let arena = self.arena_mut();
                let mut sl = alloc_slice_reserved(&mut arena.val_slab, n, RedValue::nil())?;
                let base = sl.start();
                for offset in 0..n {
                    arena.val_slab[base + offset] = RedValue::from_int((s + offset as i128) as i64);
                }
                sl.len = sl.cap;
                Self::push_slot(arena, HeapSlot::Array(sl))
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn range_include(&self, range: RedValue, val: RedValue) -> Result<bool, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::TypeMismatch)?;
        let Some(HeapSlot::Range(rid)) = arena.slot(range) else {
            return Err(HeapError::TypeMismatch);
        };
        let (start, end, exclusive) = arena.ranges[rid as usize];
        if let Some(n) = val.as_int() {
            return Ok(n >= start && if exclusive { n < end } else { n <= end });
        }
        if let Some(f) = self.float_value(val) {
            let s = start as f64;
            let e = end as f64;
            return Ok(f >= s && if exclusive { f < e } else { f <= e });
        }
        Ok(false)
    }

    pub fn range_bounds(&self, v: RedValue, kind: i64) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(v).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(sl) => {
                let items = arena.val_slice(sl);
                match kind {
                    0 => Ok(items.first().copied().unwrap_or_else(RedValue::nil)),
                    1 => Ok(items.last().copied().unwrap_or_else(RedValue::nil)),
                    _ => Err(HeapError::TypeMismatch),
                }
            }
            HeapSlot::Range(rid) => {
                let (start, end, exclusive) = arena.ranges[rid as usize];
                let is_empty = if exclusive { end <= start } else { end < start };
                match kind {
                    0 => Ok(RedValue::from_int(start)),
                    1 => Ok(RedValue::from_int(end)),
                    2 => Ok(RedValue::from_bool(exclusive)),
                    3 => Ok(if is_empty {
                        RedValue::nil()
                    } else {
                        RedValue::from_int(start)
                    }),
                    4 => Ok(if is_empty {
                        RedValue::nil()
                    } else {
                        RedValue::from_int(if exclusive {
                            end.wrapping_sub(1)
                        } else {
                            end
                        })
                    }),
                    _ => Err(HeapError::TypeMismatch),
                }
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn val_include(&self, recv: RedValue, item: RedValue) -> Result<bool, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(recv).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Str(_) | HeapSlot::FrozenBin(_) => self.str_contains(recv, item),
            HeapSlot::Array(sl) => Ok(arena
                .val_slice(sl)
                .iter()
                .any(|&elem| self.values_equal(elem, item))),
            HeapSlot::Map(_) => self.map_has_key(recv, item),
            HeapSlot::Range(_) => self.range_include(recv, item),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn ruby_class_sym(&self, v: RedValue) -> u32 {
        if v.is_nil() {
            return intern_symbol("NilClass");
        }
        if v.0 == RED_TRUE {
            return intern_symbol("TrueClass");
        }
        if v.0 == RED_FALSE {
            return intern_symbol("FalseClass");
        }
        if v.is_int() {
            return intern_symbol("Integer");
        }
        if v.is_flonum() {
            return intern_symbol("Float");
        }
        if v.is_symbol() {
            return intern_symbol("Symbol");
        }
        if v.is_pid() {
            return intern_symbol("Actor");
        }
        match self.slot(v) {
            Some(HeapSlot::Float(_)) => intern_symbol("Float"),
            Some(HeapSlot::Str(_)) | Some(HeapSlot::FrozenBin(_)) => intern_symbol("String"),
            Some(HeapSlot::Array(_)) => intern_symbol("Array"),
            Some(HeapSlot::Map(_)) => intern_symbol("Hash"),
            Some(HeapSlot::Range(_)) => intern_symbol("Range"),
            Some(HeapSlot::Regex { .. }) => intern_symbol("Regexp"),
            Some(HeapSlot::Closure { .. }) => intern_symbol("Proc"),
            Some(HeapSlot::Object { class_id, .. }) => class_id,
            None => intern_symbol("NilClass"),
        }
    }

    pub fn is_a(&self, v: RedValue, target_sym: u32) -> bool {
        if target_sym == intern_symbol("Object") {
            return true;
        }
        let cls = self.ruby_class_sym(v);
        if cls == target_sym {
            return true;
        }
        if target_sym == intern_symbol("Numeric")
            && (cls == intern_symbol("Integer") || cls == intern_symbol("Float"))
        {
            return true;
        }
        class_has_ancestor(cls, target_sym)
    }

    pub fn closure_slot(&self, v: RedValue) -> Option<u32> {
        match self.slot(v) {
            Some(HeapSlot::Closure { slot_id, .. }) => Some(slot_id),
            _ => None,
        }
    }

    pub fn closure_env_get(&self, v: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::TypeMismatch)?;
        match arena.slot(v) {
            Some(HeapSlot::Closure { env, .. }) => Ok(arena
                .val_slice(env)
                .get(idx)
                .copied()
                .unwrap_or(RedValue::nil())),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn str_bytes(&self, v: RedValue) -> Result<&str, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(v).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Str(sl) => {
                core::str::from_utf8(arena.str_slice(sl)).map_err(|_| HeapError::TypeMismatch)
            }
            HeapSlot::FrozenBin(bid) => core::str::from_utf8(&arena.frozen_bins[bid as usize])
                .map_err(|_| HeapError::TypeMismatch),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn str_raw_bytes(&self, v: RedValue) -> Result<&[u8], HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(v).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Str(sl) => Ok(arena.str_slice(sl)),
            HeapSlot::FrozenBin(bid) => Ok(arena.frozen_bins[bid as usize].as_ref()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    /// Concatenates two strings directly inside `str_slab` with zero temporary `String` allocations.
    /// Safe under self-aliasing (`str_concat(s, s)`).
    pub fn str_concat(&mut self, a: RedValue, b: RedValue) -> Result<RedValue, HeapError> {
        let (a_slot, b_slot) = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            let sa = arena.slot(a).ok_or(HeapError::InvalidHandle)?;
            let sb = arena.slot(b).ok_or(HeapError::InvalidHandle)?;
            // Validate UTF-8 and types before mutating arena.
            for slot in [sa, sb] {
                match slot {
                    HeapSlot::Str(sl) => {
                        let _ = core::str::from_utf8(arena.str_slice(sl))
                            .map_err(|_| HeapError::TypeMismatch)?;
                    }
                    HeapSlot::FrozenBin(bid) => {
                        let _ = core::str::from_utf8(&arena.frozen_bins[bid as usize])
                            .map_err(|_| HeapError::TypeMismatch)?;
                    }
                    _ => return Err(HeapError::TypeMismatch),
                }
            }
            (sa, sb)
        };
        self.check_slot_cap()?;
        let arena = self.arena_mut();
        let a_len = match a_slot {
            HeapSlot::Str(sl) => sl.len as usize,
            HeapSlot::FrozenBin(bid) => arena.frozen_bins[bid as usize].len(),
            _ => unreachable!(),
        };
        let b_len = match b_slot {
            HeapSlot::Str(sl) => sl.len as usize,
            HeapSlot::FrozenBin(bid) => arena.frozen_bins[bid as usize].len(),
            _ => unreachable!(),
        };
        let total = a_len.checked_add(b_len).ok_or(HeapError::OutOfMemory)?;
        if total == 0 {
            return Self::push_slot(arena, HeapSlot::Str(ArenaSlice::EMPTY));
        }
        let dst_off = arena.str_slab.len();
        let dst_off_u32 = u32::try_from(dst_off).map_err(|_| HeapError::OutOfMemory)?;
        let total_u32 = u32::try_from(total).map_err(|_| HeapError::OutOfMemory)?;
        let new_total = dst_off.checked_add(total).ok_or(HeapError::OutOfMemory)?;
        arena.str_slab.resize(new_total, 0);
        match a_slot {
            HeapSlot::Str(sl) => {
                arena.str_slab.copy_within(sl.start()..sl.end(), dst_off);
            }
            HeapSlot::FrozenBin(bid) => {
                let src = &arena.frozen_bins[bid as usize];
                arena.str_slab[dst_off..dst_off + a_len].copy_from_slice(src);
            }
            _ => unreachable!(),
        }
        let dst_b = dst_off + a_len;
        match b_slot {
            HeapSlot::Str(sl) => {
                arena.str_slab.copy_within(sl.start()..sl.end(), dst_b);
            }
            HeapSlot::FrozenBin(bid) => {
                let src = &arena.frozen_bins[bid as usize];
                arena.str_slab[dst_b..dst_b + b_len].copy_from_slice(src);
            }
            _ => unreachable!(),
        }
        Self::push_slot(
            arena,
            HeapSlot::Str(ArenaSlice {
                offset: dst_off_u32,
                len: total_u32,
                cap: total_u32,
            }),
        )
    }

    /// Appends `suffix` to mutable `target` directly inside `str_slab` with zero temporary `String` allocations.
    /// Safe under self-aliasing (`str_push(s, s)`).
    pub fn str_push(&mut self, target: RedValue, suffix: RedValue) -> Result<RedValue, HeapError> {
        let tidx = target.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let (mut t_slice, suf_slot, suf_len) = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            let ts = arena.slot(target).ok_or(HeapError::InvalidHandle)?;
            let t_slice = match ts {
                HeapSlot::Str(sl) => sl,
                HeapSlot::FrozenBin(_) => return Err(HeapError::ImmutableObject),
                _ => return Err(HeapError::TypeMismatch),
            };
            let ss = arena.slot(suffix).ok_or(HeapError::InvalidHandle)?;
            let suf_len = match ss {
                HeapSlot::Str(sl) => {
                    let _ = core::str::from_utf8(arena.str_slice(sl))
                        .map_err(|_| HeapError::TypeMismatch)?;
                    sl.len as usize
                }
                HeapSlot::FrozenBin(bid) => {
                    let bytes = arena.frozen_bins[bid as usize].as_ref();
                    let _ = core::str::from_utf8(bytes).map_err(|_| HeapError::TypeMismatch)?;
                    bytes.len()
                }
                _ => return Err(HeapError::TypeMismatch),
            };
            (t_slice, ss, suf_len)
        };
        if suf_len == 0 {
            return Ok(target);
        }
        let arena = self.arena_mut();
        ensure_slice_cap(
            &mut arena.str_slab,
            &mut arena.dead_bytes,
            &mut t_slice,
            suf_len,
            0,
        )?;
        let dst_off = t_slice.end();
        match suf_slot {
            HeapSlot::Str(sl) => {
                // `sl.start()..sl.end()` remains intact even if `target == suffix`
                // and `ensure_slice_cap` relocated `t_slice` (non-tail growth preserves old bytes).
                arena.str_slab.copy_within(sl.start()..sl.end(), dst_off);
            }
            HeapSlot::FrozenBin(bid) => {
                let src = &arena.frozen_bins[bid as usize];
                arena.str_slab[dst_off..dst_off + suf_len].copy_from_slice(src);
            }
            _ => unreachable!(),
        }
        t_slice.len = u32::try_from(t_slice.len as usize + suf_len)
            .map_err(|_| HeapError::OutOfMemory)?;
        arena.slots[tidx] = HeapSlot::Str(t_slice);
        Ok(target)
    }

    pub fn str_len(&self, v: RedValue) -> Result<usize, HeapError> {
        Ok(self.str_bytes(v)?.len())
    }

    pub fn str_freeze(&mut self, target: RedValue) -> Result<RedValue, HeapError> {
        let idx = target.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let slot = *arena.slots.get(idx).ok_or(HeapError::InvalidHandle)?;
        match slot {
            HeapSlot::FrozenBin(_) => Ok(target),
            HeapSlot::Str(mut sl) => {
                let bytes: Arc<[u8]> = Arc::from(arena.str_slice(sl));
                let bid =
                    u32::try_from(arena.frozen_bins.len()).map_err(|_| HeapError::OutOfMemory)?;
                arena.frozen_bins.push(bytes);
                abandon_slice(&mut arena.str_slab, &mut arena.dead_bytes, &mut sl);
                arena.slots[idx] = HeapSlot::FrozenBin(bid);
                Ok(target)
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn arr_push(&mut self, arr: RedValue, val: RedValue) -> Result<RedValue, HeapError> {
        let idx = arr.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let mut sl = match arena.slots.get(idx).copied().ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(sl) => sl,
            _ => return Err(HeapError::TypeMismatch),
        };
        ensure_slice_cap(
            &mut arena.val_slab,
            &mut arena.dead_bytes,
            &mut sl,
            1,
            RedValue::nil(),
        )?;
        let dst = sl.end();
        arena.val_slab[dst] = val;
        sl.len += 1;
        arena.slots[idx] = HeapSlot::Array(sl);
        Ok(arr)
    }

    pub fn arr_get(&self, arr: RedValue, index: i64) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        let sl = match arena.slot(arr).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(sl) => sl,
            _ => return Err(HeapError::TypeMismatch),
        };
        let items = arena.val_slice(sl);
        let len = items.len() as i64;
        let resolved = if index < 0 { len + index } else { index };
        if resolved < 0 || resolved >= len {
            return Ok(RedValue::nil());
        }
        Ok(items[resolved as usize])
    }

    pub fn arr_set(
        &mut self,
        arr: RedValue,
        index: i64,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let aidx = arr.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let mut sl = match arena
            .slots
            .get(aidx)
            .copied()
            .ok_or(HeapError::InvalidHandle)?
        {
            HeapSlot::Array(sl) => sl,
            _ => return Err(HeapError::TypeMismatch),
        };
        if index < 0 {
            let resolved = (sl.len as i64) + index;
            if resolved < 0 {
                return Err(HeapError::IndexOutOfBounds);
            }
            arena.val_slab[sl.start() + resolved as usize] = val;
            return Ok(val);
        }
        let idx = index as usize;
        if idx >= self.max_objects {
            return Err(HeapError::OutOfMemory);
        }
        let old_len = sl.len as usize;
        if idx >= old_len {
            let add = idx + 1 - old_len;
            ensure_slice_cap(
                &mut arena.val_slab,
                &mut arena.dead_bytes,
                &mut sl,
                add,
                RedValue::nil(),
            )?;
            let start = sl.start();
            for p in start + old_len..start + idx + 1 {
                arena.val_slab[p] = RedValue::nil();
            }
            sl.len = u32::try_from(idx + 1).map_err(|_| HeapError::OutOfMemory)?;
            arena.slots[aidx] = HeapSlot::Array(sl);
        }
        arena.val_slab[sl.start() + idx] = val;
        Ok(val)
    }

    pub fn arr_len(&self, arr: RedValue) -> Result<usize, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(arr).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(sl) => Ok(sl.len as usize),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    #[inline]
    fn float_value(&self, v: RedValue) -> Option<f64> {
        if let Some(f) = v.as_flonum() {
            Some(f)
        } else if let Some(HeapSlot::Float(f)) = self.slot(v) {
            Some(f)
        } else {
            None
        }
    }

    #[inline]
    fn mix64(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    fn hash_bytes(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01B3);
        }
        Self::mix64(h ^ 0xA076_1D64_78BD_642F)
    }

    pub fn hash_value(&self, v: RedValue) -> u64 {
        if let Some(n) = v.as_int() {
            return Self::mix64((n as u64) ^ 0x9E37_79B9_7F4A_7C15);
        }
        if let Some(f) = self.float_value(v) {
            if f.is_finite()
                && f.fract() == 0.0
                && f >= (i64::MIN as f64)
                && f < 9_223_372_036_854_775_808.0
            {
                let i = f as i64;
                if (i as f64) == f {
                    return Self::mix64((i as u64) ^ 0x9E37_79B9_7F4A_7C15);
                }
            }
            let norm = if f == 0.0 { 0.0 } else { f };
            return Self::mix64(norm.to_bits() ^ 0xBF58_476D_1CE4_E5B9);
        }
        if !v.is_heap_handle() {
            return Self::mix64((v.0 as u64) ^ 0x517C_C1B7_2722_0A95);
        }
        let Some(arena) = self.arena.as_deref() else {
            return Self::mix64((v.0 as u64) ^ 0x2D35_8DCC_AA6C_78A5);
        };
        match arena.slot(v) {
            Some(HeapSlot::Str(sl)) => Self::hash_bytes(arena.str_slice(sl)),
            Some(HeapSlot::FrozenBin(bid)) => {
                Self::hash_bytes(arena.frozen_bins[bid as usize].as_ref())
            }
            Some(HeapSlot::Array(sl)) => {
                Self::mix64((sl.len as u64) ^ 0xE703_7ED1_A0B4_28DB)
            }
            Some(HeapSlot::Map(mid)) => {
                Self::mix64((arena.maps[mid as usize].entries.len as u64) ^ 0x8EBC_6AF0_9C88_C6E3)
            }
            Some(HeapSlot::Closure { slot_id, env }) => {
                Self::mix64(((slot_id as u64) << 32) | (env.len as u64))
            }
            Some(HeapSlot::Range(rid)) => {
                let (start, end, exclusive) = arena.ranges[rid as usize];
                let h = (start as u64)
                    ^ ((end as u64).rotate_left(21))
                    ^ (u64::from(exclusive) << 63)
                    ^ 0x3C6E_F372_FE94_F82A;
                Self::mix64(h)
            }
            Some(HeapSlot::Regex { pattern, flags }) => Self::mix64(
                Self::hash_bytes(arena.str_slice(pattern))
                    ^ ((flags as u64) << 56)
                    ^ 0xA5A5_5A5A_3333_CCCC,
            ),
            Some(HeapSlot::Object { .. }) | Some(HeapSlot::Float(_)) | None => {
                Self::mix64((v.0 as u64) ^ 0x2D35_8DCC_AA6C_78A5)
            }
        }
    }

    fn map_find_pos(
        &self,
        arena: &HeapArena,
        map: ArenaMap,
        key: RedValue,
        key_hash: u64,
    ) -> Option<usize> {
        let entries = arena.map_entries(map);
        let index = arena.map_index(map);
        if index.is_empty() {
            for (pos, &(k, _)) in entries.iter().enumerate() {
                if k.0 == key.0 || self.values_equal(k, key) {
                    return Some(pos);
                }
            }
            return None;
        }
        let mask = index.len() - 1;
        let mut slot = (key_hash as usize) & mask;
        loop {
            let entry = index[slot];
            if entry == 0 {
                return None;
            }
            if entry != RED_MAP_TOMBSTONE {
                let pos = (entry - 1) as usize;
                let ek = entries[pos].0;
                if ek.0 == key.0 || self.values_equal(ek, key) {
                    return Some(pos);
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    fn map_rebuild_index_in_place(arena: &mut HeapArena, mid: usize, hashes: &[u64]) -> Result<(), HeapError> {
        let mut old_index = arena.maps[mid].index;
        abandon_slice(&mut arena.map_index_slab, &mut arena.dead_bytes, &mut old_index);
        let cap = (hashes.len() * 2).max(16).next_power_of_two();
        let mut new_index = alloc_slice_reserved(&mut arena.map_index_slab, cap, 0)?;
        let base = new_index.start();
        let mask = cap - 1;
        for (pos, &h) in hashes.iter().enumerate() {
            let mut probe = (h as usize) & mask;
            while arena.map_index_slab[base + probe] != 0 {
                probe = (probe + 1) & mask;
            }
            arena.map_index_slab[base + probe] = (pos as u32) + 1;
        }
        new_index.len = new_index.cap;
        arena.maps[mid].index = new_index;
        arena.maps[mid].tombstones = 0;
        Ok(())
    }

    fn map_insert_into_index(arena: &mut HeapArena, mid: usize, pos: usize, hash: u64) {
        let idx_sl = arena.maps[mid].index;
        let base = idx_sl.start();
        let len = idx_sl.len as usize;
        let mask = len - 1;
        let mut probe = (hash as usize) & mask;
        loop {
            let cur = arena.map_index_slab[base + probe];
            if cur == 0 || cur == RED_MAP_TOMBSTONE {
                if cur == RED_MAP_TOMBSTONE {
                    arena.maps[mid].tombstones = arena.maps[mid].tombstones.saturating_sub(1);
                }
                arena.map_index_slab[base + probe] = (pos as u32) + 1;
                return;
            }
            probe = (probe + 1) & mask;
        }
    }

    pub fn map_get(&self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        let mid = match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => mid as usize,
            _ => return Err(HeapError::TypeMismatch),
        };
        let m = arena.maps[mid];
        if m.index.len == 0 {
            for &(k, v) in arena.map_entries(m) {
                if k.0 == key.0 || self.values_equal(k, key) {
                    return Ok(v);
                }
            }
            return Ok(m.default_val);
        }
        let key_hash = self.hash_value(key);
        Ok(self
            .map_find_pos(arena, m, key, key_hash)
            .map(|pos| arena.map_entries_slab[m.entries.start() + pos].1)
            .unwrap_or(m.default_val))
    }

    pub fn map_set(
        &mut self,
        map: RedValue,
        key: RedValue,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let key_hash = self.hash_value(key);
        let (mid, found_pos, need_rebuild, hashes) = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            let mid = match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
                HeapSlot::Map(mid) => mid as usize,
                _ => return Err(HeapError::TypeMismatch),
            };
            let m = arena.maps[mid];
            let pos = self.map_find_pos(arena, m, key, key_hash);
            let next_len = (m.entries.len as usize) + usize::from(pos.is_none());
            let rebuild = pos.is_none()
                && next_len > RED_MAP_INDEX_THRESHOLD
                && (m.index.len == 0
                    || (next_len + m.tombstones as usize) * 10 >= (m.index.len as usize) * 7);
            let hashes = if rebuild {
                let entries = arena.map_entries(m);
                let mut h = Vec::with_capacity(entries.len() + 1);
                for &(k, _) in entries {
                    h.push(self.hash_value(k));
                }
                h.push(key_hash);
                h
            } else {
                Vec::new()
            };
            (mid, pos, rebuild, hashes)
        };

        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        if let Some(pos) = found_pos {
            let base = arena.maps[mid].entries.start();
            arena.map_entries_slab[base + pos].1 = val;
            return Ok(val);
        }

        let mut entries_sl = arena.maps[mid].entries;
        ensure_slice_cap(
            &mut arena.map_entries_slab,
            &mut arena.dead_bytes,
            &mut entries_sl,
            1,
            (RedValue::nil(), RedValue::nil()),
        )?;
        let new_pos = entries_sl.len as usize;
        let dst = entries_sl.end();
        arena.map_entries_slab[dst] = (key, val);
        entries_sl.len += 1;
        arena.maps[mid].entries = entries_sl;

        if need_rebuild {
            Self::map_rebuild_index_in_place(arena, mid, &hashes)?;
        } else if arena.maps[mid].index.len > 0 {
            Self::map_insert_into_index(arena, mid, new_pos, key_hash);
        }
        Ok(val)
    }

    pub fn map_len(&self, map: RedValue) -> Result<usize, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => Ok(arena.maps[mid as usize].entries.len as usize),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn map_clear(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let mid = match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => mid as usize,
            _ => return Err(HeapError::TypeMismatch),
        };
        let mut old_index = arena.maps[mid].index;
        abandon_slice(&mut arena.map_index_slab, &mut arena.dead_bytes, &mut old_index);
        arena.maps[mid].entries.len = 0;
        arena.maps[mid].index = ArenaSlice::EMPTY;
        arena.maps[mid].tombstones = 0;
        Ok(map)
    }

    pub fn obj_get_slot(&self, obj: RedValue, slot_idx: usize) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        let fields = match arena.slot(obj).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Object { fields, .. } => arena.field_slice(fields),
            _ => return Err(HeapError::TypeMismatch),
        };
        Ok(fields
            .get(slot_idx)
            .map(|p| if p.1 .0 == RED_UNDEF { RedValue::nil() } else { p.1 })
            .unwrap_or_else(RedValue::nil))
    }

    pub fn obj_set_slot(
        &mut self,
        obj: RedValue,
        slot_idx: usize,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let oidx = obj.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let (class_id, mut fields) = match arena
            .slots
            .get(oidx)
            .copied()
            .ok_or(HeapError::InvalidHandle)?
        {
            HeapSlot::Object { class_id, fields } => (class_id, fields),
            _ => return Err(HeapError::TypeMismatch),
        };
        if slot_idx < fields.len as usize {
            arena.field_slab[fields.start() + slot_idx].1 = val;
            return Ok(val);
        }
        // Live shape-evolution guard: allow growing an older live instance when
        // its class's evolved append-only shape now includes `slot_idx`.
        let Some(shape_id) = class_shape(class_id) else {
            return Err(HeapError::IndexOutOfBounds);
        };
        let field_syms = shape_fields(shape_id);
        if slot_idx >= field_syms.len() {
            return Err(HeapError::IndexOutOfBounds);
        }
        let old_len = fields.len as usize;
        let add = slot_idx + 1 - old_len;
        ensure_slice_cap(
            &mut arena.field_slab,
            &mut arena.dead_bytes,
            &mut fields,
            add,
            (0, RedValue(RED_UNDEF)),
        )?;
        let base = fields.start();
        for p in old_len..=slot_idx {
            arena.field_slab[base + p] = (field_syms[p], RedValue(RED_UNDEF));
        }
        fields.len = u32::try_from(slot_idx + 1).map_err(|_| HeapError::OutOfMemory)?;
        arena.field_slab[base + slot_idx].1 = val;
        arena.slots[oidx] = HeapSlot::Object { class_id, fields };
        Ok(val)
    }

    pub fn obj_get_field(&self, obj: RedValue, field_id: u32) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        let fields = match arena.slot(obj).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Object { fields, .. } => arena.field_slice(fields),
            _ => return Err(HeapError::TypeMismatch),
        };
        for &(id, val) in fields {
            if id == field_id {
                return Ok(if val.0 == RED_UNDEF {
                    RedValue::nil()
                } else {
                    val
                });
            }
        }
        Ok(RedValue::nil())
    }

    pub fn obj_ivar_defined(&self, obj: RedValue, slot_or_field: RedValue) -> bool {
        let Some(arena) = self.arena.as_deref() else {
            return false;
        };
        let Some(HeapSlot::Object { fields, .. }) = arena.slot(obj) else {
            return false;
        };
        let fs = arena.field_slice(fields);
        if let Some(idx) = slot_or_field.as_int() {
            if idx < 0 {
                return false;
            }
            return fs
                .get(idx as usize)
                .is_some_and(|(_, v)| v.0 != RED_UNDEF);
        }
        if let Some(field_id) = slot_or_field.as_symbol() {
            return fs.iter().any(|&(id, v)| id == field_id && v.0 != RED_UNDEF);
        }
        false
    }

    pub fn obj_set_field(
        &mut self,
        obj: RedValue,
        field_id: u32,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let oidx = obj.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let (class_id, mut fields) = match arena
            .slots
            .get(oidx)
            .copied()
            .ok_or(HeapError::InvalidHandle)?
        {
            HeapSlot::Object { class_id, fields } => (class_id, fields),
            _ => return Err(HeapError::TypeMismatch),
        };
        let base = fields.start();
        let len = fields.len as usize;
        for pos in base..base + len {
            if arena.field_slab[pos].0 == field_id {
                arena.field_slab[pos].1 = val;
                return Ok(val);
            }
        }
        ensure_slice_cap(
            &mut arena.field_slab,
            &mut arena.dead_bytes,
            &mut fields,
            1,
            (0, RedValue(RED_UNDEF)),
        )?;
        let dst = fields.end();
        arena.field_slab[dst] = (field_id, val);
        fields.len += 1;
        arena.slots[oidx] = HeapSlot::Object { class_id, fields };
        Ok(val)
    }

    pub fn values_equal(&self, a: RedValue, b: RedValue) -> bool {
        self.values_equal_depth(a, b, 0)
    }

    fn values_equal_depth(&self, a: RedValue, b: RedValue, depth: usize) -> bool {
        if a.0 == b.0 {
            if let Some(HeapSlot::Float(f)) = self.slot(a) {
                return !f.is_nan();
            }
            return true;
        }
        if depth >= MAX_VALUE_DEPTH {
            return false;
        }
        if let Some(fa) = self.float_value(a) {
            if let Some(fb) = self.float_value(b) {
                return fa == fb;
            }
            if let Some(ib) = b.as_int() {
                return fa == (ib as f64);
            }
            return false;
        }
        if let Some(fb) = self.float_value(b) {
            if let Some(ia) = a.as_int() {
                return (ia as f64) == fb;
            }
            return false;
        }
        let Some(arena) = self.arena.as_deref() else {
            return false;
        };
        let (Some(oa), Some(ob)) = (arena.slot(a), arena.slot(b)) else {
            return false;
        };
        match (oa, ob) {
            (HeapSlot::Float(fa), HeapSlot::Float(fb)) => fa == fb,
            (HeapSlot::Str(sa), HeapSlot::Str(sb)) => arena.str_slice(sa) == arena.str_slice(sb),
            (HeapSlot::FrozenBin(ba), HeapSlot::FrozenBin(bb)) => {
                let fa = &arena.frozen_bins[ba as usize];
                let fb = &arena.frozen_bins[bb as usize];
                Arc::ptr_eq(fa, fb) || fa.as_ref() == fb.as_ref()
            }
            (HeapSlot::Str(sa), HeapSlot::FrozenBin(bb)) => {
                arena.str_slice(sa) == arena.frozen_bins[bb as usize].as_ref()
            }
            (HeapSlot::FrozenBin(ba), HeapSlot::Str(sb)) => {
                arena.frozen_bins[ba as usize].as_ref() == arena.str_slice(sb)
            }
            (HeapSlot::Array(va), HeapSlot::Array(vb)) => {
                let sa = arena.val_slice(va);
                let sb = arena.val_slice(vb);
                sa.len() == sb.len()
                    && sa
                        .iter()
                        .zip(sb.iter())
                        .all(|(&x, &y)| self.values_equal_depth(x, y, depth + 1))
            }
            (HeapSlot::Map(ma), HeapSlot::Map(mb)) => {
                let ea = arena.map_entries(arena.maps[ma as usize]);
                let eb = arena.map_entries(arena.maps[mb as usize]);
                ea.len() == eb.len()
                    && ea.iter().all(|&(ka, va)| {
                        eb.iter().any(|&(kb, vb)| {
                            self.values_equal_depth(ka, kb, depth + 1)
                                && self.values_equal_depth(va, vb, depth + 1)
                        })
                    })
            }
            (
                HeapSlot::Closure {
                    slot_id: sa,
                    env: ea,
                },
                HeapSlot::Closure {
                    slot_id: sb,
                    env: eb,
                },
            ) => {
                let va = arena.val_slice(ea);
                let vb = arena.val_slice(eb);
                sa == sb
                    && va.len() == vb.len()
                    && va
                        .iter()
                        .zip(vb.iter())
                        .all(|(&x, &y)| self.values_equal_depth(x, y, depth + 1))
            }
            (HeapSlot::Range(ra), HeapSlot::Range(rb)) => {
                arena.ranges[ra as usize] == arena.ranges[rb as usize]
            }
            (
                HeapSlot::Regex {
                    pattern: pa,
                    flags: fa,
                },
                HeapSlot::Regex {
                    pattern: pb,
                    flags: fb,
                },
            ) => fa == fb && arena.str_slice(pa) == arena.str_slice(pb),
            _ => false,
        }
    }

    pub fn type_of(&self, v: RedValue) -> i64 {
        if v.is_nil() {
            RED_TYPE_NIL
        } else if v.is_bool() {
            RED_TYPE_BOOL
        } else if v.is_int() {
            RED_TYPE_INT
        } else if v.is_flonum() {
            RED_TYPE_FLOAT
        } else if v.is_symbol() {
            RED_TYPE_SYM
        } else if v.is_pid() {
            RED_TYPE_PID
        } else if let Some(slot) = self.slot(v) {
            match slot {
                HeapSlot::Float(_) => RED_TYPE_FLOAT,
                HeapSlot::Str(_) => RED_TYPE_STR,
                HeapSlot::FrozenBin(_) => RED_TYPE_FROZEN_BIN,
                HeapSlot::Array(_) => RED_TYPE_ARRAY,
                HeapSlot::Map(_) => RED_TYPE_MAP,
                HeapSlot::Object { .. } => RED_TYPE_OBJECT,
                HeapSlot::Closure { .. } => RED_TYPE_CLOSURE,
                HeapSlot::Range(_) => RED_TYPE_RANGE,
                HeapSlot::Regex { .. } => RED_TYPE_REGEX,
            }
        } else {
            RED_TYPE_NIL
        }
    }

    /// PHP truthiness: `false`, `nil`, `0`, `0.0`, `""`, `"0"`, `[]`, `{}` are falsy.
    pub fn php_is_truthy(&self, v: RedValue) -> bool {
        if v.is_nil() || v.0 == RED_FALSE {
            return false;
        }
        if let Some(n) = v.as_int() {
            return n != 0;
        }
        if let Some(f) = v.as_flonum() {
            return f != 0.0;
        }
        if let Some(arena) = self.arena.as_deref() {
            if let Some(slot) = arena.slot(v) {
                return match slot {
                    HeapSlot::Float(f) => f != 0.0,
                    HeapSlot::Str(sl) => {
                        let b = arena.str_slice(sl);
                        !b.is_empty() && b != b"0"
                    }
                    HeapSlot::FrozenBin(bid) => {
                        let b = arena.frozen_bins[bid as usize].as_ref();
                        !b.is_empty() && b != b"0"
                    }
                    HeapSlot::Array(sl) => sl.len > 0,
                    HeapSlot::Map(mid) => arena.maps[mid as usize].entries.len > 0,
                    HeapSlot::Object { .. }
                    | HeapSlot::Closure { .. }
                    | HeapSlot::Range(_)
                    | HeapSlot::Regex { .. } => true,
                };
            }
        }
        true
    }

    /// PHP `+`: supports Fixnum addition + numeric string coercion (`"15" + 5 => 20`).
    pub fn php_add(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        let to_num = |heap: &ActorHeap, v: RedValue| -> Result<i64, HeapError> {
            if let Some(n) = v.as_int() {
                return Ok(n);
            }
            if v.is_nil() || v.0 == RED_FALSE {
                return Ok(0);
            }
            if v.0 == RED_TRUE {
                return Ok(1);
            }
            if let Ok(s) = heap.str_bytes(v) {
                if let Ok(n) = s.trim().parse::<i64>() {
                    return Ok(n);
                }
            }
            Err(HeapError::TypeMismatch)
        };
        let a = to_num(self, lhs)?;
        let b = to_num(self, rhs)?;
        Ok(RedValue::from_int(a.wrapping_add(b)))
    }

    fn as_f64(&self, v: RedValue) -> Result<f64, HeapError> {
        if let Some(n) = v.as_int() {
            return Ok(n as f64);
        }
        if let Some(f) = v.as_flonum() {
            return Ok(f);
        }
        match self.slot(v) {
            Some(HeapSlot::Float(f)) => Ok(f),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn ruby_add(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            return Ok(RedValue::from_int(a.wrapping_add(b)));
        }
        if self.is_str_or_bin(lhs) {
            return self.str_concat(lhs, rhs);
        }
        let fa = self.as_f64(lhs)?;
        let fb = self.as_f64(rhs)?;
        self.alloc_float(fa + fb)
    }

    pub fn ruby_sub(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            return Ok(RedValue::from_int(a.wrapping_sub(b)));
        }
        let fa = self.as_f64(lhs)?;
        let fb = self.as_f64(rhs)?;
        self.alloc_float(fa - fb)
    }

    pub fn ruby_mul(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            return Ok(RedValue::from_int(a.wrapping_mul(b)));
        }
        let fa = self.as_f64(lhs)?;
        let fb = self.as_f64(rhs)?;
        self.alloc_float(fa * fb)
    }

    pub fn ruby_div(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            if b == 0 {
                return Err(HeapError::DivideByZero);
            }
            return Ok(RedValue::from_int(a.wrapping_div(b)));
        }
        let fa = self.as_f64(lhs)?;
        let fb = self.as_f64(rhs)?;
        if fb == 0.0 {
            return Err(HeapError::DivideByZero);
        }
        self.alloc_float(fa / fb)
    }

    pub fn ruby_lt(&self, lhs: RedValue, rhs: RedValue) -> Result<bool, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            return Ok(a < b);
        }
        let fa = self.as_f64(lhs)?;
        let fb = self.as_f64(rhs)?;
        Ok(fa < fb)
    }

    pub fn str_contains(&self, haystack: RedValue, needle: RedValue) -> Result<bool, HeapError> {
        let h = self.str_raw_bytes(haystack)?;
        let n = self.str_raw_bytes(needle)?;
        if n.is_empty() {
            return Ok(true);
        }
        Ok(h.windows(n.len()).any(|w| w == n))
    }

    pub fn val_len(&self, v: RedValue) -> Result<usize, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(v).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Str(sl) => Ok(sl.len as usize),
            HeapSlot::FrozenBin(bid) => Ok(arena.frozen_bins[bid as usize].len()),
            HeapSlot::Array(sl) => Ok(sl.len as usize),
            HeapSlot::Map(mid) => Ok(arena.maps[mid as usize].entries.len as usize),
            HeapSlot::Range(_) => self.range_len(v),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn push_item(&mut self, target: RedValue, val: RedValue) -> Result<RedValue, HeapError> {
        match self.slot(target).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(_) => self.arr_push(target, val),
            HeapSlot::Str(_) => self.str_push(target, val),
            HeapSlot::FrozenBin(_) => Err(HeapError::ImmutableObject),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn index_get(&self, target: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        match self.slot(target).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(_) => {
                let idx = key.as_int().ok_or(HeapError::TypeMismatch)?;
                self.arr_get(target, idx)
            }
            HeapSlot::Map(_) => self.map_get(target, key),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn index_set(
        &mut self,
        target: RedValue,
        key: RedValue,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        match self.slot(target).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Array(_) => {
                let idx = key.as_int().ok_or(HeapError::TypeMismatch)?;
                self.arr_set(target, idx, val)
            }
            HeapSlot::Map(_) => self.map_set(target, key, val),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn format_value(&self, v: RedValue) -> String {
        self.format_value_depth(v, 0)
    }

    fn format_value_depth(&self, v: RedValue, depth: usize) -> String {
        if v.is_nil() {
            return "nil".to_string();
        }
        if v.0 == RED_FALSE {
            return "false".to_string();
        }
        if v.0 == RED_TRUE {
            return "true".to_string();
        }
        if let Some(n) = v.as_int() {
            return n.to_string();
        }
        if let Some(f) = v.as_flonum() {
            return format_ruby_float(f);
        }
        if let Some(sym_id) = v.as_symbol() {
            return symbol_name(sym_id).unwrap_or_else(|| format!("sym#{sym_id}"));
        }
        if let Some(pid) = v.as_pid() {
            return format!("#<Actor:{pid}>");
        }
        if depth >= MAX_VALUE_DEPTH {
            return "...".to_string();
        }
        let Some(arena) = self.arena.as_deref() else {
            return format!("#<Raw:{}>", v.0);
        };
        let Some(slot) = arena.slot(v) else {
            return format!("#<Raw:{}>", v.0);
        };
        match slot {
            HeapSlot::Str(sl) => String::from_utf8_lossy(arena.str_slice(sl)).into_owned(),
            HeapSlot::FrozenBin(bid) => {
                String::from_utf8_lossy(&arena.frozen_bins[bid as usize]).into_owned()
            }
            HeapSlot::Float(f) => format_ruby_float(f),
            HeapSlot::Array(sl) => {
                let parts: Vec<String> = arena
                    .val_slice(sl)
                    .iter()
                    .map(|&item| self.format_value_depth(item, depth + 1))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            HeapSlot::Map(mid) => {
                let parts: Vec<String> = arena
                    .map_entries(arena.maps[mid as usize])
                    .iter()
                    .map(|&(k, val)| {
                        format!(
                            "{}=>{}",
                            self.format_value_depth(k, depth + 1),
                            self.format_value_depth(val, depth + 1)
                        )
                    })
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            HeapSlot::Object { class_id, .. } => {
                let cname = symbol_name(class_id).unwrap_or_else(|| format!("Class#{class_id}"));
                format!("#<{cname}>")
            }
            HeapSlot::Closure { slot_id, .. } => {
                format!("#<Proc:slot#{slot_id}>")
            }
            HeapSlot::Range(rid) => {
                let (start, end, exclusive) = arena.ranges[rid as usize];
                if exclusive {
                    format!("{start}...{end}")
                } else {
                    format!("{start}..{end}")
                }
            }
            HeapSlot::Regex { pattern, flags } => {
                let pat = String::from_utf8_lossy(arena.str_slice(pattern));
                format_regex(&pat, flags)
            }
        }
    }

    pub fn obj_class_id(&self, v: RedValue) -> Option<u32> {
        match self.slot(v) {
            Some(HeapSlot::Object { class_id, .. }) => Some(class_id),
            _ => None,
        }
    }

    pub fn str_split(&mut self, s: RedValue, sep: RedValue) -> Result<RedValue, HeapError> {
        let src = self.str_bytes(s)?.to_string();
        let parts: Vec<String> = if sep.is_nil() {
            src.split_whitespace().map(|p| p.to_string()).collect()
        } else {
            let delim = self.str_bytes(sep)?.to_string();
            if delim.is_empty() {
                src.chars().map(|c| c.to_string()).collect()
            } else {
                src.split(&delim).map(|p| p.to_string()).collect()
            }
        };
        let mut handles = Vec::with_capacity(parts.len());
        for part in parts {
            handles.push(self.alloc_str(part)?);
        }
        self.alloc_array(handles)
    }

    pub fn str_strip(&mut self, s: RedValue) -> Result<RedValue, HeapError> {
        let trimmed = self.str_bytes(s)?.trim().to_string();
        self.alloc_str(trimmed)
    }

    pub fn arr_join(&mut self, arr: RedValue, sep: RedValue) -> Result<RedValue, HeapError> {
        let sep_str = if sep.is_nil() {
            String::new()
        } else {
            self.str_bytes(sep)?.to_string()
        };
        let items = self.array_items_cloned(arr)?;
        let mut out = String::new();
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                out.push_str(&sep_str);
            }
            out.push_str(&self.format_value(item));
        }
        self.alloc_str(out)
    }

    pub fn str_starts_with(&self, s: RedValue, prefix: RedValue) -> Result<bool, HeapError> {
        let h = self.str_raw_bytes(s)?;
        let p = self.str_raw_bytes(prefix)?;
        Ok(h.starts_with(p))
    }

    pub fn str_ends_with(&self, s: RedValue, suffix: RedValue) -> Result<bool, HeapError> {
        let h = self.str_raw_bytes(s)?;
        let suf = self.str_raw_bytes(suffix)?;
        Ok(h.ends_with(suf))
    }

    pub fn str_replace(
        &mut self,
        s: RedValue,
        from: RedValue,
        to: RedValue,
    ) -> Result<RedValue, HeapError> {
        let src = self.str_bytes(s)?.to_string();
        let pat = self.str_bytes(from)?.to_string();
        let rep = self.str_bytes(to)?.to_string();
        let replaced = if pat.is_empty() {
            src
        } else {
            src.replace(&pat, &rep)
        };
        self.alloc_str(replaced)
    }

    pub fn val_to_i(&self, v: RedValue) -> Result<RedValue, HeapError> {
        if v.is_int() {
            return Ok(v);
        }
        if v.is_nil() || v.0 == RED_FALSE {
            return Ok(RedValue::from_int(0));
        }
        if v.0 == RED_TRUE {
            return Ok(RedValue::from_int(1));
        }
        if let Some(f) = v.as_flonum() {
            return Ok(RedValue::from_int(f as i64));
        }
        match self.slot(v) {
            Some(HeapSlot::Float(f)) => Ok(RedValue::from_int(f as i64)),
            Some(HeapSlot::Str(_)) | Some(HeapSlot::FrozenBin(_)) => {
                let s = self.str_bytes(v)?.trim_start();
                let mut end = 0usize;
                for (i, b) in s.bytes().enumerate() {
                    if i == 0 && (b == b'+' || b == b'-') {
                        end = 1;
                    } else if b.is_ascii_digit() {
                        end = i + 1;
                    } else {
                        break;
                    }
                }
                let n = if end > 0 {
                    s[..end].parse::<i64>().unwrap_or(0)
                } else {
                    0
                };
                Ok(RedValue::from_int(n))
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn val_to_f(&mut self, v: RedValue) -> Result<RedValue, HeapError> {
        let f = if let Some(n) = v.as_int() {
            n as f64
        } else if let Some(f) = v.as_flonum() {
            f
        } else if v.is_nil() || v.0 == RED_FALSE {
            0.0
        } else if v.0 == RED_TRUE {
            1.0
        } else {
            match self.slot(v) {
                Some(HeapSlot::Float(val)) => val,
                Some(HeapSlot::Str(_)) | Some(HeapSlot::FrozenBin(_)) => {
                    self.str_bytes(v)?.trim().parse::<f64>().unwrap_or(0.0)
                }
                _ => return Err(HeapError::TypeMismatch),
            }
        };
        self.alloc_float(f)
    }

    pub fn map_keys(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let keys: Vec<RedValue> = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
                HeapSlot::Map(mid) => arena
                    .map_entries(arena.maps[mid as usize])
                    .iter()
                    .map(|&(k, _)| k)
                    .collect(),
                _ => return Err(HeapError::TypeMismatch),
            }
        };
        self.alloc_array(keys)
    }

    pub fn map_values(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let vals: Vec<RedValue> = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
                HeapSlot::Map(mid) => arena
                    .map_entries(arena.maps[mid as usize])
                    .iter()
                    .map(|&(_, v)| v)
                    .collect(),
                _ => return Err(HeapError::TypeMismatch),
            }
        };
        self.alloc_array(vals)
    }

    #[inline]
    pub fn map_entry_key(&self, map: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => Ok(arena
                .map_entries(arena.maps[mid as usize])
                .get(idx)
                .map(|&(k, _)| k)
                .unwrap_or(RedValue::nil())),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    #[inline]
    pub fn map_entry_val(&self, map: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => Ok(arena
                .map_entries(arena.maps[mid as usize])
                .get(idx)
                .map(|&(_, v)| v)
                .unwrap_or(RedValue::nil())),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    /// Formats a value to a Rust `String` without allocating on the actor heap.
    pub fn val_to_string_lossy(&self, v: RedValue) -> String {
        if let Some(f) = v.as_flonum() {
            return DetachedValue::Float(f).display_string();
        }
        if v.is_heap_handle() {
            if let Ok(dv) = self.detach(v) {
                return dv.display_string();
            }
            return self.format_value(v);
        }
        DetachedValue::Imm(v.0).display_string()
    }

    pub fn map_has_key(&self, map: RedValue, key: RedValue) -> Result<bool, HeapError> {
        let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
        let m = match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
            HeapSlot::Map(mid) => arena.maps[mid as usize],
            _ => return Err(HeapError::TypeMismatch),
        };
        let key_hash = if m.index.len == 0 {
            0
        } else {
            self.hash_value(key)
        };
        Ok(self.map_find_pos(arena, m, key, key_hash).is_some())
    }

    pub fn map_delete(&mut self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let key_hash = self.hash_value(key);
        let (mid, found_pos) = {
            let arena = self.arena.as_deref().ok_or(HeapError::InvalidHandle)?;
            let mid = match arena.slot(map).ok_or(HeapError::InvalidHandle)? {
                HeapSlot::Map(mid) => mid as usize,
                _ => return Err(HeapError::TypeMismatch),
            };
            let pos = self.map_find_pos(arena, arena.maps[mid], key, key_hash);
            (mid, pos)
        };
        let Some(pos) = found_pos else {
            return Ok(RedValue::nil());
        };
        let arena = self.arena.as_deref_mut().ok_or(HeapError::InvalidHandle)?;
        let mut entries_sl = arena.maps[mid].entries;
        let base = entries_sl.start();
        let len = entries_sl.len as usize;
        let removed = arena.map_entries_slab[base + pos].1;
        if pos + 1 < len {
            arena
                .map_entries_slab
                .copy_within(base + pos + 1..base + len, base + pos);
        }
        entries_sl.len -= 1;
        arena.maps[mid].entries = entries_sl;

        let mut idx_sl = arena.maps[mid].index;
        if idx_sl.len > 0 {
            if (entries_sl.len as usize) <= RED_MAP_INDEX_THRESHOLD {
                abandon_slice(&mut arena.map_index_slab, &mut arena.dead_bytes, &mut idx_sl);
                arena.maps[mid].index = ArenaSlice::EMPTY;
                arena.maps[mid].tombstones = 0;
            } else {
                let target = (pos as u32) + 1;
                let mut cleared = false;
                let ibase = idx_sl.start();
                let ilen = idx_sl.len as usize;
                for slot in &mut arena.map_index_slab[ibase..ibase + ilen] {
                    let cur = *slot;
                    if cur == 0 || cur == RED_MAP_TOMBSTONE {
                        continue;
                    }
                    if cur == target {
                        *slot = RED_MAP_TOMBSTONE;
                        arena.maps[mid].tombstones += 1;
                        cleared = true;
                    } else if cur > target {
                        *slot = cur - 1;
                    }
                }
                if !cleared || arena.maps[mid].tombstones > entries_sl.len / 2 {
                    abandon_slice(&mut arena.map_index_slab, &mut arena.dead_bytes, &mut idx_sl);
                    arena.maps[mid].index = ArenaSlice::EMPTY;
                    arena.maps[mid].tombstones = 0;
                }
            }
        }
        Ok(removed)
    }

    pub fn str_slice_by_key(
        &mut self,
        target: RedValue,
        key: RedValue,
    ) -> Result<RedValue, HeapError> {
        let s = self.str_bytes(target)?.to_string();
        if let Some(HeapSlot::Range(rid)) = self.slot(key) {
            let (start, end, exclusive) = self.arena.as_deref().unwrap().ranges[rid as usize];
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let s_idx = if start < 0 { len + start } else { start };
            if s_idx < 0 || s_idx > len {
                return Ok(RedValue::nil());
            }
            let e_idx = if end < 0 { len + end } else { end };
            let end_excl = if exclusive { e_idx } else { e_idx + 1 };
            if end_excl <= s_idx {
                return self.alloc_str("");
            }
            let end_clamped = end_excl.min(len);
            let out: String = chars[s_idx as usize..end_clamped as usize].iter().collect();
            return self.alloc_str(out);
        }
        if let Some(idx) = key.as_int() {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let pos = if idx < 0 { len + idx } else { idx };
            if pos < 0 || pos >= len {
                return Ok(RedValue::nil());
            }
            return self.alloc_str(chars[pos as usize].to_string());
        }
        Err(HeapError::TypeMismatch)
    }

    pub fn str_ljust(
        &mut self,
        target: RedValue,
        width: i64,
        pad_opt: RedValue,
    ) -> Result<RedValue, HeapError> {
        let s = self.str_bytes(target)?.to_string();
        let pad = if pad_opt.is_nil() {
            " ".to_string()
        } else {
            self.str_bytes(pad_opt)?.to_string()
        };
        if pad.is_empty() {
            return Err(HeapError::TypeMismatch);
        }
        let cur_len = s.chars().count() as i64;
        if cur_len >= width {
            return self.alloc_str(s);
        }
        let need = (width - cur_len) as usize;
        let mut out = String::with_capacity(s.len() + need * pad.len().max(1));
        out.push_str(&s);
        for ch in pad.chars().cycle().take(need) {
            out.push(ch);
        }
        self.alloc_str(out)
    }

    pub fn regex_quote(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 8);
        for ch in s.chars() {
            if matches!(
                ch,
                '\\' | '.'
                    | '+'
                    | '*'
                    | '?'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '^'
                    | '$'
                    | '|'
                    | '/'
            ) {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    }

    pub fn val_empty(&self, v: RedValue) -> Result<bool, HeapError> {
        Ok(self.val_len(v)? == 0)
    }

    pub fn detach(&self, v: RedValue) -> Result<DetachedValue, HeapError> {
        self.detach_depth(v, 0)
    }

    fn detach_depth(&self, v: RedValue, depth: usize) -> Result<DetachedValue, HeapError> {
        if let Some(f) = v.as_flonum() {
            return Ok(DetachedValue::Float(f));
        }
        if !v.is_heap_handle() {
            return Ok(DetachedValue::Imm(v.0));
        }
        if depth >= MAX_VALUE_DEPTH {
            return Err(HeapError::MaxDepthExceeded);
        }
        let Some(arena) = self.arena.as_deref() else {
            return Ok(DetachedValue::Imm(v.0));
        };
        let Some(slot) = arena.slot(v) else {
            return Ok(DetachedValue::Imm(v.0));
        };
        match slot {
            HeapSlot::Float(f) => Ok(DetachedValue::Float(f)),
            HeapSlot::Str(sl) => {
                let s = core::str::from_utf8(arena.str_slice(sl))
                    .map_err(|_| HeapError::TypeMismatch)?;
                Ok(DetachedValue::Str(s.to_string()))
            }
            HeapSlot::FrozenBin(bid) => {
                Ok(DetachedValue::FrozenBin(Arc::clone(&arena.frozen_bins[bid as usize])))
            }
            HeapSlot::Array(sl) => {
                let items = arena.val_slice(sl);
                let mut out = Vec::with_capacity(items.len());
                for &item in items {
                    out.push(self.detach_depth(item, depth + 1)?);
                }
                Ok(DetachedValue::Array(out))
            }
            HeapSlot::Map(mid) => {
                let m = arena.maps[mid as usize];
                let entries = arena.map_entries(m);
                let mut out = Vec::with_capacity(entries.len());
                for &(k, val) in entries {
                    out.push((
                        self.detach_depth(k, depth + 1)?,
                        self.detach_depth(val, depth + 1)?,
                    ));
                }
                if m.default_val.0 == RED_NIL {
                    Ok(DetachedValue::Map(out))
                } else {
                    let def = self.detach_depth(m.default_val, depth + 1)?;
                    Ok(DetachedValue::MapWithDefault {
                        entries: out,
                        default_val: Box::new(def),
                    })
                }
            }
            HeapSlot::Object { class_id, fields } => {
                let fs = arena.field_slice(fields);
                let mut out = Vec::with_capacity(fs.len());
                for &(id, val) in fs {
                    out.push((id, self.detach_depth(val, depth + 1)?));
                }
                Ok(DetachedValue::Object {
                    class_id,
                    fields: out,
                })
            }
            HeapSlot::Closure { slot_id, env } => {
                let ev = arena.val_slice(env);
                let mut out = Vec::with_capacity(ev.len());
                for &val in ev {
                    out.push(self.detach_depth(val, depth + 1)?);
                }
                Ok(DetachedValue::Closure { slot_id, env: out })
            }
            HeapSlot::Range(rid) => {
                let (start, end, exclusive) = arena.ranges[rid as usize];
                Ok(DetachedValue::Range {
                    start,
                    end,
                    exclusive,
                })
            }
            HeapSlot::Regex { pattern, flags } => {
                let s = core::str::from_utf8(arena.str_slice(pattern))
                    .map_err(|_| HeapError::TypeMismatch)?;
                Ok(DetachedValue::Regex {
                    pattern: s.to_string(),
                    flags,
                })
            }
        }
    }

    pub fn attach(&mut self, d: DetachedValue) -> Result<RedValue, HeapError> {
        match d {
            DetachedValue::Imm(raw) => Ok(RedValue(raw)),
            DetachedValue::Float(f) => self.alloc_float(f),
            DetachedValue::Str(s) => self.alloc_str(s),
            DetachedValue::FrozenBin(b) => self.alloc_frozen_bin(b),
            DetachedValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.attach(item)?);
                }
                self.alloc_array(out)
            }
            DetachedValue::Map(entries) => {
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    out.push((self.attach(k)?, self.attach(v)?));
                }
                self.alloc_map(out)
            }
            DetachedValue::MapWithDefault {
                entries,
                default_val,
            } => {
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    out.push((self.attach(k)?, self.attach(v)?));
                }
                let def = self.attach(*default_val)?;
                self.alloc_map_with_default(out, def)
            }
            DetachedValue::Object { class_id, fields } => {
                let mut out = Vec::with_capacity(fields.len());
                for (id, v) in fields {
                    out.push((id, self.attach(v)?));
                }
                self.check_slot_cap()?;
                let arena = self.arena_mut();
                let sl = alloc_slice_from(&mut arena.field_slab, &out)?;
                Self::push_slot(
                    arena,
                    HeapSlot::Object {
                        class_id,
                        fields: sl,
                    },
                )
            }
            DetachedValue::Closure { slot_id, env } => {
                let mut out = Vec::with_capacity(env.len());
                for v in env {
                    out.push(self.attach(v)?);
                }
                self.alloc_closure(slot_id, out)
            }
            DetachedValue::Range {
                start,
                end,
                exclusive,
            } => self.alloc_range(start, end, exclusive),
            DetachedValue::Regex { pattern, flags } => {
                self.check_slot_cap()?;
                let arena = self.arena_mut();
                let pat_sl = alloc_slice_from(&mut arena.str_slab, pattern.as_bytes())?;
                Self::push_slot(
                    arena,
                    HeapSlot::Regex {
                        pattern: pat_sl,
                        flags,
                    },
                )
            }
        }
    }

    /// Reclaims unreachable heap objects using fast $O(1)$ slab reset when all
    /// `roots` are immediates, or Cheney copying/compacting GC preserving cycles
    /// when any root is a heap handle. Remaps every handle in `roots` in place,
    /// rebuilds `map_index_slab` for surviving maps with `> RED_MAP_INDEX_THRESHOLD`
    /// entries, and returns `reclaimed_count`.
    pub fn collect_garbage_roots(&mut self, roots: &mut [RedValue]) -> usize {
        let Some(arena) = self.arena.as_deref_mut() else {
            return 0;
        };
        let old_len = arena.slots.len();
        if old_len == 0 {
            return 0;
        }
        if !roots.iter().any(|r| r.is_heap_handle()) {
            arena.reset_keeping_capacity();
            return old_len;
        }

        let old = *self.arena.take().unwrap();
        let new_arena = cheney_compact_owned(old, roots);
        let new_len = new_arena.slots.len();
        let maps_len = new_arena.maps.len();
        self.arena = Some(Box::new(new_arena));

        // Rebuild hash indices for surviving large maps after all keys are remapped.
        for mid in 0..maps_len {
            let entries_sl = self.arena.as_deref().unwrap().maps[mid].entries;
            if (entries_sl.len as usize) > RED_MAP_INDEX_THRESHOLD {
                let hashes: Vec<u64> = {
                    let arena = self.arena.as_deref().unwrap();
                    let entries = &arena.map_entries_slab[entries_sl.start()..entries_sl.end()];
                    entries.iter().map(|&(k, _)| self.hash_value(k)).collect()
                };
                let arena = self.arena.as_deref_mut().unwrap();
                let _ = Self::map_rebuild_index_in_place(arena, mid, &hashes);
            }
        }

        old_len.saturating_sub(new_len)
    }

    /// Reclaims unreachable heap objects using fast $O(1)$ clear when `root` is
    /// an immediate or Cheney copying/compacting GC preserving cycles when `root`
    /// is a heap handle. Returns `(remapped_root, reclaimed_count)`.
    pub fn collect_garbage(&mut self, root: RedValue) -> (RedValue, usize) {
        let mut roots = [root];
        let reclaimed = self.collect_garbage_roots(&mut roots);
        (roots[0], reclaimed)
    }
}
