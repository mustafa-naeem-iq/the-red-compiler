use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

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
    index: Vec<u32>,
    tombstones: usize,
}

impl Default for RedMap {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            default_val: RedValue::nil(),
            index: Vec::new(),
            tombstones: 0,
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
            index: Vec::new(),
            tombstones: 0,
        }
    }

    pub fn with_default(entries: Vec<(RedValue, RedValue)>, default_val: RedValue) -> Self {
        Self {
            entries,
            default_val,
            index: Vec::new(),
            tombstones: 0,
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

    fn rebuild_index_with_hashes(&mut self, hashes: &[u64]) {
        let cap = (self.entries.len() * 2).max(16).next_power_of_two();
        self.index.clear();
        self.index.resize(cap, 0);
        self.tombstones = 0;
        let mask = cap - 1;
        for (pos, &h) in hashes.iter().enumerate() {
            let mut slot = (h as usize) & mask;
            while self.index[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.index[slot] = (pos as u32) + 1;
        }
    }

    fn insert_into_index(&mut self, pos: usize, hash: u64) {
        let mask = self.index.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let cur = self.index[slot];
            if cur == 0 || cur == RED_MAP_TOMBSTONE {
                if cur == RED_MAP_TOMBSTONE {
                    self.tombstones = self.tombstones.saturating_sub(1);
                }
                self.index[slot] = (pos as u32) + 1;
                return;
            }
            slot = (slot + 1) & mask;
        }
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
            DetachedValue::Map(entries)
            | DetachedValue::MapWithDefault { entries, .. } => {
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
#[derive(Clone, Debug)]
pub struct ActorHeap {
    words: Vec<i64>,
    objects: Vec<HeapObject>,
    max_objects: usize,
}

impl Default for ActorHeap {
    fn default() -> Self {
        Self {
            words: Vec::new(),
            objects: Vec::new(),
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
            words: Vec::new(),
            objects: Vec::new(),
            max_objects: max_objects.max(1),
        }
    }

    pub fn max_objects(&self) -> usize {
        self.max_objects
    }

    pub fn set_max_objects(&mut self, max_objects: usize) {
        self.max_objects = max_objects.max(1);
    }

    pub fn clear(&mut self) {
        self.words.clear();
        self.objects.clear();
    }

    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    pub fn word_count(&self) -> usize {
        self.words.len()
    }

    pub fn alloc_words(&mut self, count: usize) -> Option<usize> {
        let cur = self.words.len();
        let new_len = cur.checked_add(count)?;
        if new_len > DEFAULT_MAX_ACTOR_WORDS {
            return None;
        }
        self.words.resize(new_len, 0);
        Some(cur)
    }

    pub fn load_word(&self, offset: usize) -> Option<i64> {
        self.words.get(offset).copied()
    }

    pub fn store_word(&mut self, offset: usize, val: i64) -> Option<i64> {
        let slot = self.words.get_mut(offset)?;
        *slot = val;
        Some(val)
    }

    fn alloc_obj(&mut self, obj: HeapObject) -> Result<RedValue, HeapError> {
        if self.objects.len() >= self.max_objects {
            return Err(HeapError::OutOfMemory);
        }
        let idx = self.objects.len() as u32;
        self.objects.push(obj);
        Ok(RedValue::from_heap_handle(idx))
    }

    pub fn alloc_str(&mut self, s: impl Into<String>) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Str(s.into()))
    }

    pub fn alloc_frozen_bin(&mut self, bytes: Arc<[u8]>) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::FrozenBin(bytes))
    }

    pub fn alloc_float(&mut self, f: f64) -> Result<RedValue, HeapError> {
        if let Some(rv) = RedValue::from_flonum(f) {
            return Ok(rv);
        }
        self.alloc_obj(HeapObject::Float(f))
    }

    pub fn alloc_array(&mut self, items: Vec<RedValue>) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Array(items))
    }

    pub fn alloc_map(&mut self, entries: Vec<(RedValue, RedValue)>) -> Result<RedValue, HeapError> {
        self.alloc_map_with_default(entries, RedValue::nil())
    }

    pub fn alloc_map_with_default(
        &mut self,
        entries: Vec<(RedValue, RedValue)>,
        default_val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let mut map = RedMap::with_default(entries, default_val);
        if map.entries.len() > RED_MAP_INDEX_THRESHOLD {
            let hashes: Vec<u64> = map
                .entries
                .iter()
                .map(|&(k, _)| self.hash_value(k))
                .collect();
            map.rebuild_index_with_hashes(&hashes);
        }
        self.alloc_obj(HeapObject::Map(map))
    }

    pub fn alloc_object(&mut self, class_id: u32) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Object {
            class_id,
            fields: Vec::new(),
        })
    }

    pub fn alloc_object_with_shape(
        &mut self,
        class_id: u32,
        shape_id: u32,
    ) -> Result<RedValue, HeapError> {
        let field_syms = shape_fields(shape_id);
        let mut fields = Vec::with_capacity(field_syms.len());
        for &sym in field_syms.iter() {
            fields.push((sym, RedValue(RED_UNDEF)));
        }
        self.alloc_obj(HeapObject::Object { class_id, fields })
    }

    pub fn alloc_closure(
        &mut self,
        slot_id: u32,
        env: Vec<RedValue>,
    ) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Closure { slot_id, env })
    }

    pub fn alloc_range(
        &mut self,
        start: i64,
        end: i64,
        exclusive: bool,
    ) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Range {
            start,
            end,
            exclusive,
        })
    }

    pub fn alloc_regex(&mut self, pattern: String, flags: u8) -> Result<RedValue, HeapError> {
        crate::regex_engine::Regex::compile(&pattern, flags).map_err(|_| HeapError::TypeMismatch)?;
        self.alloc_obj(HeapObject::Regex { pattern, flags })
    }

    pub fn regex_parts(&self, v: RedValue) -> Option<(&str, u8)> {
        match self.get(v) {
            Some(HeapObject::Regex { pattern, flags }) => Some((pattern.as_str(), *flags)),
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

    fn resolve_str_and_regex(&self, lhs: RedValue, rhs: RedValue) -> Result<(String, String, u8), HeapError> {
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
        let re = crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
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
        let re = crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        Ok(re.find(&s).map_err(|_| HeapError::TypeMismatch)?.is_some())
    }

    pub fn regex_match_array(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if lhs.is_nil() || rhs.is_nil() {
            return Ok(RedValue::nil());
        }
        let (s, pat, flags) = self.resolve_str_and_regex(lhs, rhs)?;
        let re = crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        let Some(m) = re.find(&s).map_err(|_| HeapError::TypeMismatch)? else {
            return Ok(RedValue::nil());
        };
        let mut items = Vec::with_capacity(1 + m.captures.len());
        items.push(self.alloc_str(s[m.full.0..m.full.1].to_string())?);
        for cap in m.captures {
            match cap {
                Some((a, b)) => items.push(self.alloc_str(s[a..b].to_string())?),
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
        let re = crate::regex_engine::Regex::compile(&pat, flags).map_err(|_| HeapError::TypeMismatch)?;
        let matches = re.scan(&s).map_err(|_| HeapError::TypeMismatch)?;
        let has_caps = re.num_captures() > 0;
        let mut out = Vec::with_capacity(matches.len());
        for m in matches {
            if has_caps {
                let mut caps = Vec::with_capacity(m.captures.len());
                for c in m.captures {
                    match c {
                        Some((a, b)) => caps.push(self.alloc_str(s[a..b].to_string())?),
                        None => caps.push(RedValue::nil()),
                    }
                }
                out.push(self.alloc_array(caps)?);
            } else {
                out.push(self.alloc_str(s[m.full.0..m.full.1].to_string())?);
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
        let entries: Vec<(RedValue, RedValue)> = match self.get(src) {
            Some(HeapObject::Map(m)) => m.entries.clone(),
            _ => return Err(HeapError::TypeMismatch),
        };
        for (k, v) in entries {
            self.map_set(dst, k, v)?;
        }
        Ok(dst)
    }

    pub fn array_items_cloned(&self, v: RedValue) -> Result<Vec<RedValue>, HeapError> {
        match self.get(v) {
            Some(HeapObject::Array(items)) => Ok(items.clone()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn range_len(&self, v: RedValue) -> Result<usize, HeapError> {
        let Some(HeapObject::Range {
            start,
            end,
            exclusive,
        }) = self.get(v)
        else {
            return Err(HeapError::TypeMismatch);
        };
        let span = (*end as i128) - (*start as i128);
        let len = if *exclusive {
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
        match self.get(v).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(items) => {
                let copy = items.clone();
                self.alloc_array(copy)
            }
            HeapObject::Range {
                start,
                end,
                exclusive,
            } => {
                let s = *start as i128;
                let e = *end as i128;
                let excl = *exclusive;
                let count = if excl {
                    (e - s).max(0)
                } else {
                    (e - s + 1).max(0)
                };
                if count > self.max_objects as i128 {
                    return Err(HeapError::OutOfMemory);
                }
                let n = count as usize;
                let mut items = Vec::with_capacity(n);
                for offset in 0..count {
                    items.push(RedValue::from_int((s + offset) as i64));
                }
                self.alloc_array(items)
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn range_include(&self, range: RedValue, val: RedValue) -> Result<bool, HeapError> {
        let Some(HeapObject::Range {
            start,
            end,
            exclusive,
        }) = self.get(range)
        else {
            return Err(HeapError::TypeMismatch);
        };
        if let Some(n) = val.as_int() {
            return Ok(n >= *start && if *exclusive { n < *end } else { n <= *end });
        }
        if let Some(f) = self.float_value(val) {
            let s = *start as f64;
            let e = *end as f64;
            return Ok(f >= s && if *exclusive { f < e } else { f <= e });
        }
        Ok(false)
    }

    pub fn range_bounds(&self, v: RedValue, kind: i64) -> Result<RedValue, HeapError> {
        match self.get(v).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(items) => match kind {
                0 => Ok(items.first().copied().unwrap_or_else(RedValue::nil)),
                1 => Ok(items.last().copied().unwrap_or_else(RedValue::nil)),
                _ => Err(HeapError::TypeMismatch),
            },
            HeapObject::Range {
                start,
                end,
                exclusive,
            } => {
                let is_empty = if *exclusive {
                    end <= start
                } else {
                    end < start
                };
                match kind {
                    0 => Ok(RedValue::from_int(*start)),
                    1 => Ok(RedValue::from_int(*end)),
                    2 => Ok(RedValue::from_bool(*exclusive)),
                    3 => Ok(if is_empty {
                        RedValue::nil()
                    } else {
                        RedValue::from_int(*start)
                    }),
                    4 => Ok(if is_empty {
                        RedValue::nil()
                    } else {
                        RedValue::from_int(if *exclusive {
                            end.wrapping_sub(1)
                        } else {
                            *end
                        })
                    }),
                    _ => Err(HeapError::TypeMismatch),
                }
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn val_include(&self, recv: RedValue, item: RedValue) -> Result<bool, HeapError> {
        match self.get(recv).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Str(_) | HeapObject::FrozenBin(_) => self.str_contains(recv, item),
            HeapObject::Array(items) => Ok(items.iter().any(|&elem| self.values_equal(elem, item))),
            HeapObject::Map(_) => self.map_has_key(recv, item),
            HeapObject::Range { .. } => self.range_include(recv, item),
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
        match self.get(v) {
            Some(HeapObject::Float(_)) => intern_symbol("Float"),
            Some(HeapObject::Str(_)) | Some(HeapObject::FrozenBin(_)) => intern_symbol("String"),
            Some(HeapObject::Array(_)) => intern_symbol("Array"),
            Some(HeapObject::Map(_)) => intern_symbol("Hash"),
            Some(HeapObject::Range { .. }) => intern_symbol("Range"),
            Some(HeapObject::Regex { .. }) => intern_symbol("Regexp"),
            Some(HeapObject::Closure { .. }) => intern_symbol("Proc"),
            Some(HeapObject::Object { class_id, .. }) => *class_id,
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
        match self.get(v) {
            Some(HeapObject::Closure { slot_id, .. }) => Some(*slot_id),
            _ => None,
        }
    }

    pub fn closure_env_get(&self, v: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        match self.get(v) {
            Some(HeapObject::Closure { env, .. }) => {
                Ok(env.get(idx).copied().unwrap_or(RedValue::nil()))
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn get(&self, v: RedValue) -> Option<&HeapObject> {
        let idx = v.as_heap_handle()?;
        self.objects.get(idx)
    }

    pub fn get_mut(&mut self, v: RedValue) -> Option<&mut HeapObject> {
        let idx = v.as_heap_handle()?;
        self.objects.get_mut(idx)
    }

    pub fn str_bytes(&self, v: RedValue) -> Result<&str, HeapError> {
        match self.get(v).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Str(s) => Ok(s.as_str()),
            HeapObject::FrozenBin(b) => {
                core::str::from_utf8(b).map_err(|_| HeapError::TypeMismatch)
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn str_concat(&mut self, a: RedValue, b: RedValue) -> Result<RedValue, HeapError> {
        let sa = self.str_bytes(a)?.to_string();
        let sb = self.str_bytes(b)?;
        let mut combined = String::with_capacity(sa.len() + sb.len());
        combined.push_str(&sa);
        combined.push_str(sb);
        self.alloc_str(combined)
    }

    pub fn str_push(&mut self, target: RedValue, suffix: RedValue) -> Result<RedValue, HeapError> {
        let idx = target.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        if idx >= self.objects.len() {
            return Err(HeapError::InvalidHandle);
        }
        let add = self.str_bytes(suffix)?.to_string();
        match &mut self.objects[idx] {
            HeapObject::Str(s) => {
                s.push_str(&add);
                Ok(target)
            }
            HeapObject::FrozenBin(_) => Err(HeapError::ImmutableObject),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn str_len(&self, v: RedValue) -> Result<usize, HeapError> {
        Ok(self.str_bytes(v)?.len())
    }

    pub fn str_freeze(&mut self, target: RedValue) -> Result<RedValue, HeapError> {
        let idx = target.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let obj = self.objects.get_mut(idx).ok_or(HeapError::InvalidHandle)?;
        match obj {
            HeapObject::FrozenBin(_) => Ok(target),
            HeapObject::Str(s) => {
                let bytes: Arc<[u8]> = Arc::from(s.as_bytes());
                *obj = HeapObject::FrozenBin(bytes);
                Ok(target)
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn arr_push(&mut self, arr: RedValue, val: RedValue) -> Result<RedValue, HeapError> {
        match self.get_mut(arr).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(items) => {
                items.push(val);
                Ok(arr)
            }
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn arr_get(&self, arr: RedValue, index: i64) -> Result<RedValue, HeapError> {
        let items = match self.get(arr).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(v) => v,
            _ => return Err(HeapError::TypeMismatch),
        };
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
        if index < 0 {
            let items = match self.get_mut(arr).ok_or(HeapError::InvalidHandle)? {
                HeapObject::Array(v) => v,
                _ => return Err(HeapError::TypeMismatch),
            };
            let resolved = (items.len() as i64) + index;
            if resolved < 0 {
                return Err(HeapError::IndexOutOfBounds);
            }
            items[resolved as usize] = val;
            return Ok(val);
        }
        let idx = index as usize;
        if idx >= self.max_objects {
            return Err(HeapError::OutOfMemory);
        }
        let items = match self.get_mut(arr).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(v) => v,
            _ => return Err(HeapError::TypeMismatch),
        };
        if idx >= items.len() {
            items.resize(idx + 1, RedValue::nil());
        }
        items[idx] = val;
        Ok(val)
    }

    pub fn arr_len(&self, arr: RedValue) -> Result<usize, HeapError> {
        match self.get(arr).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(v) => Ok(v.len()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    #[inline]
    fn float_value(&self, v: RedValue) -> Option<f64> {
        if let Some(f) = v.as_flonum() {
            Some(f)
        } else if let Some(HeapObject::Float(f)) = self.get(v) {
            Some(*f)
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
        match self.get(v) {
            Some(HeapObject::Str(s)) => Self::hash_bytes(s.as_bytes()),
            Some(HeapObject::FrozenBin(b)) => Self::hash_bytes(b.as_ref()),
            Some(HeapObject::Array(a)) => Self::mix64((a.len() as u64) ^ 0xE703_7ED1_A0B4_28DB),
            Some(HeapObject::Map(m)) => Self::mix64((m.len() as u64) ^ 0x8EBC_6AF0_9C88_C6E3),
            Some(HeapObject::Closure { slot_id, env }) => {
                Self::mix64(((*slot_id as u64) << 32) | (env.len() as u64))
            }
            Some(HeapObject::Range {
                start,
                end,
                exclusive,
            }) => {
                let h = (*start as u64)
                    ^ ((*end as u64).rotate_left(21))
                    ^ (u64::from(*exclusive) << 63)
                    ^ 0x3C6E_F372_FE94_F82A;
                Self::mix64(h)
            }
            Some(HeapObject::Regex { pattern, flags }) => {
                Self::mix64(Self::hash_bytes(pattern.as_bytes()) ^ ((*flags as u64) << 56) ^ 0xA5A5_5A5A_3333_CCCC)
            }
            Some(HeapObject::Object { .. }) | Some(HeapObject::Float(_)) | None => {
                Self::mix64((v.0 as u64) ^ 0x2D35_8DCC_AA6C_78A5)
            }
        }
    }

    fn map_find_pos(&self, map: &RedMap, key: RedValue, key_hash: u64) -> Option<usize> {
        if map.index.is_empty() {
            for (pos, &(k, _)) in map.entries.iter().enumerate() {
                if k.0 == key.0 || self.values_equal(k, key) {
                    return Some(pos);
                }
            }
            return None;
        }
        let mask = map.index.len() - 1;
        let mut slot = (key_hash as usize) & mask;
        loop {
            let entry = map.index[slot];
            if entry == 0 {
                return None;
            }
            if entry != RED_MAP_TOMBSTONE {
                let pos = (entry - 1) as usize;
                let ek = map.entries[pos].0;
                if ek.0 == key.0 || self.values_equal(ek, key) {
                    return Some(pos);
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn map_get(&self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let m = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => m,
            _ => return Err(HeapError::TypeMismatch),
        };
        if m.index.is_empty() {
            for &(k, v) in &m.entries {
                if k.0 == key.0 || self.values_equal(k, key) {
                    return Ok(v);
                }
            }
            return Ok(m.default_val);
        }
        let key_hash = self.hash_value(key);
        Ok(self
            .map_find_pos(m, key, key_hash)
            .map(|pos| m.entries[pos].1)
            .unwrap_or(m.default_val))
    }

    pub fn map_set(
        &mut self,
        map: RedValue,
        key: RedValue,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let idx = map.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let key_hash = self.hash_value(key);
        let (found_pos, need_rebuild) = {
            let m = match self.objects.get(idx).ok_or(HeapError::InvalidHandle)? {
                HeapObject::Map(m) => m,
                _ => return Err(HeapError::TypeMismatch),
            };
            let pos = self.map_find_pos(m, key, key_hash);
            let next_len = m.entries.len() + usize::from(pos.is_none());
            let rebuild = pos.is_none()
                && next_len > RED_MAP_INDEX_THRESHOLD
                && (m.index.is_empty() || (next_len + m.tombstones) * 10 >= m.index.len() * 7);
            (pos, rebuild)
        };

        if let Some(pos) = found_pos {
            if let HeapObject::Map(m) = &mut self.objects[idx] {
                m.entries[pos].1 = val;
            }
            return Ok(val);
        }

        if need_rebuild {
            let mut hashes = {
                let m = match &self.objects[idx] {
                    HeapObject::Map(m) => m,
                    _ => unreachable!(),
                };
                let mut h = Vec::with_capacity(m.entries.len() + 1);
                for &(k, _) in &m.entries {
                    h.push(self.hash_value(k));
                }
                h
            };
            hashes.push(key_hash);
            if let HeapObject::Map(m) = &mut self.objects[idx] {
                m.entries.push((key, val));
                m.rebuild_index_with_hashes(&hashes);
            }
            return Ok(val);
        }

        if let HeapObject::Map(m) = &mut self.objects[idx] {
            let new_pos = m.entries.len();
            m.entries.push((key, val));
            if !m.index.is_empty() {
                m.insert_into_index(new_pos, key_hash);
            }
        }
        Ok(val)
    }

    pub fn map_len(&self, map: RedValue) -> Result<usize, HeapError> {
        match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => Ok(m.len()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn map_clear(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let m = match self.get_mut(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => m,
            _ => return Err(HeapError::TypeMismatch),
        };
        m.entries.clear();
        m.index.clear();
        m.tombstones = 0;
        Ok(map)
    }

    pub fn obj_get_slot(&self, obj: RedValue, slot_idx: usize) -> Result<RedValue, HeapError> {
        let fields = match self.get(obj).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Object { fields, .. } => fields,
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
        let (class_id, fields) = match self.get_mut(obj).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Object { class_id, fields } => (*class_id, fields),
            _ => return Err(HeapError::TypeMismatch),
        };
        if let Some(slot) = fields.get_mut(slot_idx) {
            slot.1 = val;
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
        while fields.len() <= slot_idx {
            let sym = field_syms[fields.len()];
            fields.push((sym, RedValue(RED_UNDEF)));
        }
        fields[slot_idx].1 = val;
        Ok(val)
    }

    pub fn obj_get_field(&self, obj: RedValue, field_id: u32) -> Result<RedValue, HeapError> {
        let fields = match self.get(obj).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Object { fields, .. } => fields,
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
        let Some(HeapObject::Object { fields, .. }) = self.get(obj) else {
            return false;
        };
        if let Some(idx) = slot_or_field.as_int() {
            if idx < 0 {
                return false;
            }
            return fields
                .get(idx as usize)
                .is_some_and(|(_, v)| v.0 != RED_UNDEF);
        }
        if let Some(field_id) = slot_or_field.as_symbol() {
            return fields
                .iter()
                .any(|&(id, v)| id == field_id && v.0 != RED_UNDEF);
        }
        false
    }

    pub fn obj_set_field(
        &mut self,
        obj: RedValue,
        field_id: u32,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let fields = match self.get_mut(obj).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Object { fields, .. } => fields,
            _ => return Err(HeapError::TypeMismatch),
        };
        for (id, slot) in fields.iter_mut() {
            if *id == field_id {
                *slot = val;
                return Ok(val);
            }
        }
        fields.push((field_id, val));
        Ok(val)
    }

    pub fn values_equal(&self, a: RedValue, b: RedValue) -> bool {
        self.values_equal_depth(a, b, 0)
    }

    fn values_equal_depth(&self, a: RedValue, b: RedValue, depth: usize) -> bool {
        if a.0 == b.0 {
            if let Some(HeapObject::Float(f)) = self.get(a) {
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
        let (Some(oa), Some(ob)) = (self.get(a), self.get(b)) else {
            return false;
        };
        match (oa, ob) {
            (HeapObject::Float(fa), HeapObject::Float(fb)) => fa == fb,
            (HeapObject::Str(sa), HeapObject::Str(sb)) => sa == sb,
            (HeapObject::FrozenBin(ba), HeapObject::FrozenBin(bb)) => {
                Arc::ptr_eq(ba, bb) || ba.as_ref() == bb.as_ref()
            }
            (HeapObject::Str(sa), HeapObject::FrozenBin(bb)) => sa.as_bytes() == bb.as_ref(),
            (HeapObject::FrozenBin(ba), HeapObject::Str(sb)) => ba.as_ref() == sb.as_bytes(),
            (HeapObject::Array(va), HeapObject::Array(vb)) => {
                va.len() == vb.len()
                    && va
                        .iter()
                        .zip(vb.iter())
                        .all(|(&x, &y)| self.values_equal_depth(x, y, depth + 1))
            }
            (HeapObject::Map(ma), HeapObject::Map(mb)) => {
                ma.len() == mb.len()
                    && ma.entries.iter().all(|&(ka, va)| {
                        mb.entries.iter().any(|&(kb, vb)| {
                            self.values_equal_depth(ka, kb, depth + 1)
                                && self.values_equal_depth(va, vb, depth + 1)
                        })
                    })
            }
            (
                HeapObject::Closure {
                    slot_id: sa,
                    env: ea,
                },
                HeapObject::Closure {
                    slot_id: sb,
                    env: eb,
                },
            ) => {
                sa == sb
                    && ea.len() == eb.len()
                    && ea
                        .iter()
                        .zip(eb.iter())
                        .all(|(&x, &y)| self.values_equal_depth(x, y, depth + 1))
            }
            (
                HeapObject::Range {
                    start: sa,
                    end: ea,
                    exclusive: xa,
                },
                HeapObject::Range {
                    start: sb,
                    end: eb,
                    exclusive: xb,
                },
            ) => sa == sb && ea == eb && xa == xb,
            (
                HeapObject::Regex {
                    pattern: pa,
                    flags: fa,
                },
                HeapObject::Regex {
                    pattern: pb,
                    flags: fb,
                },
            ) => pa == pb && fa == fb,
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
        } else if let Some(obj) = self.get(v) {
            match obj {
                HeapObject::Float(_) => RED_TYPE_FLOAT,
                HeapObject::Str(_) => RED_TYPE_STR,
                HeapObject::FrozenBin(_) => RED_TYPE_FROZEN_BIN,
                HeapObject::Array(_) => RED_TYPE_ARRAY,
                HeapObject::Map(_) => RED_TYPE_MAP,
                HeapObject::Object { .. } => RED_TYPE_OBJECT,
                HeapObject::Closure { .. } => RED_TYPE_CLOSURE,
                HeapObject::Range { .. } => RED_TYPE_RANGE,
                HeapObject::Regex { .. } => RED_TYPE_REGEX,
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
        if let Some(obj) = self.get(v) {
            return match obj {
                HeapObject::Float(f) => *f != 0.0,
                HeapObject::Str(s) => !s.is_empty() && s != "0",
                HeapObject::FrozenBin(b) => !b.is_empty() && b.as_ref() != b"0",
                HeapObject::Array(a) => !a.is_empty(),
                HeapObject::Map(m) => !m.is_empty(),
                HeapObject::Object { .. } => true,
                HeapObject::Closure { .. } => true,
                HeapObject::Range { .. } => true,
                HeapObject::Regex { .. } => true,
            };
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
        match self.get(v) {
            Some(HeapObject::Float(f)) => Ok(*f),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn ruby_add(&mut self, lhs: RedValue, rhs: RedValue) -> Result<RedValue, HeapError> {
        if let (Some(a), Some(b)) = (lhs.as_int(), rhs.as_int()) {
            return Ok(RedValue::from_int(a.wrapping_add(b)));
        }
        if matches!(
            self.get(lhs),
            Some(HeapObject::Str(_)) | Some(HeapObject::FrozenBin(_))
        ) {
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

    pub fn str_raw_bytes(&self, v: RedValue) -> Result<&[u8], HeapError> {
        match self.get(v).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Str(s) => Ok(s.as_bytes()),
            HeapObject::FrozenBin(b) => Ok(b.as_ref()),
            _ => Err(HeapError::TypeMismatch),
        }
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
        match self.get(v).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Str(s) => Ok(s.len()),
            HeapObject::FrozenBin(b) => Ok(b.len()),
            HeapObject::Array(a) => Ok(a.len()),
            HeapObject::Map(m) => Ok(m.len()),
            HeapObject::Range { .. } => self.range_len(v),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn push_item(&mut self, target: RedValue, val: RedValue) -> Result<RedValue, HeapError> {
        match self.get(target).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(_) => self.arr_push(target, val),
            HeapObject::Str(_) => self.str_push(target, val),
            HeapObject::FrozenBin(_) => Err(HeapError::ImmutableObject),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn index_get(&self, target: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        match self.get(target).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(_) => {
                let idx = key.as_int().ok_or(HeapError::TypeMismatch)?;
                self.arr_get(target, idx)
            }
            HeapObject::Map(_) => self.map_get(target, key),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn index_set(
        &mut self,
        target: RedValue,
        key: RedValue,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        match self.get(target).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(_) => {
                let idx = key.as_int().ok_or(HeapError::TypeMismatch)?;
                self.arr_set(target, idx, val)
            }
            HeapObject::Map(_) => self.map_set(target, key, val),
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
        let Some(obj) = self.get(v) else {
            return format!("#<Raw:{}>", v.0);
        };
        match obj {
            HeapObject::Str(s) => s.clone(),
            HeapObject::FrozenBin(b) => String::from_utf8_lossy(b).into_owned(),
            HeapObject::Float(f) => format_ruby_float(*f),
            HeapObject::Array(items) => {
                let parts: Vec<String> = items
                    .iter()
                    .map(|&item| self.format_value_depth(item, depth + 1))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            HeapObject::Map(map) => {
                let parts: Vec<String> = map
                    .entries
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
            HeapObject::Object { class_id, .. } => {
                let cname = symbol_name(*class_id).unwrap_or_else(|| format!("Class#{class_id}"));
                format!("#<{cname}>")
            }
            HeapObject::Closure { slot_id, .. } => {
                format!("#<Proc:slot#{slot_id}>")
            }
            HeapObject::Range {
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
            HeapObject::Regex { pattern, flags } => format_regex(pattern, *flags),
        }
    }

    pub fn obj_class_id(&self, v: RedValue) -> Option<u32> {
        match self.get(v) {
            Some(HeapObject::Object { class_id, .. }) => Some(*class_id),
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
        let items = match self.get(arr).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Array(v) => v.clone(),
            _ => return Err(HeapError::TypeMismatch),
        };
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
        match self.get(v) {
            Some(HeapObject::Float(f)) => Ok(RedValue::from_int(*f as i64)),
            Some(HeapObject::Str(_)) | Some(HeapObject::FrozenBin(_)) => {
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
            match self.get(v) {
                Some(HeapObject::Float(val)) => *val,
                Some(HeapObject::Str(_)) | Some(HeapObject::FrozenBin(_)) => {
                    self.str_bytes(v)?.trim().parse::<f64>().unwrap_or(0.0)
                }
                _ => return Err(HeapError::TypeMismatch),
            }
        };
        self.alloc_float(f)
    }

    pub fn map_keys(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let keys: Vec<RedValue> = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => m.entries.iter().map(|&(k, _)| k).collect(),
            _ => return Err(HeapError::TypeMismatch),
        };
        self.alloc_array(keys)
    }

    pub fn map_values(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let vals: Vec<RedValue> = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => m.entries.iter().map(|&(_, v)| v).collect(),
            _ => return Err(HeapError::TypeMismatch),
        };
        self.alloc_array(vals)
    }

    #[inline]
    pub fn map_entry_key(&self, map: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => Ok(m.entries.get(idx).map(|&(k, _)| k).unwrap_or(RedValue::nil())),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    #[inline]
    pub fn map_entry_val(&self, map: RedValue, idx: usize) -> Result<RedValue, HeapError> {
        match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => Ok(m.entries.get(idx).map(|&(_, v)| v).unwrap_or(RedValue::nil())),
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
            if let Some(obj) = self.get(v) {
                return match obj {
                    HeapObject::Str(s) => s.clone(),
                    HeapObject::FrozenBin(b) => String::from_utf8_lossy(b).into_owned(),
                    HeapObject::Float(f) => DetachedValue::Float(*f).display_string(),
                    other => format!("{other:?}"),
                };
            }
        }
        DetachedValue::Imm(v.0).display_string()
    }

    pub fn map_has_key(&self, map: RedValue, key: RedValue) -> Result<bool, HeapError> {
        let m = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(m) => m,
            _ => return Err(HeapError::TypeMismatch),
        };
        let key_hash = if m.index.is_empty() {
            0
        } else {
            self.hash_value(key)
        };
        Ok(self.map_find_pos(m, key, key_hash).is_some())
    }

    pub fn map_delete(&mut self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let idx = map.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let key_hash = self.hash_value(key);
        let found_pos = {
            let m = match self.objects.get(idx).ok_or(HeapError::InvalidHandle)? {
                HeapObject::Map(m) => m,
                _ => return Err(HeapError::TypeMismatch),
            };
            self.map_find_pos(m, key, key_hash)
        };
        if let Some(pos) = found_pos {
            if let HeapObject::Map(m) = &mut self.objects[idx] {
                let removed = m.entries.remove(pos).1;
                if !m.index.is_empty() {
                    if m.entries.len() <= RED_MAP_INDEX_THRESHOLD {
                        m.index.clear();
                        m.tombstones = 0;
                    } else {
                        let target = (pos as u32) + 1;
                        let mut cleared = false;
                        for slot in m.index.iter_mut() {
                            let cur = *slot;
                            if cur == 0 || cur == RED_MAP_TOMBSTONE {
                                continue;
                            }
                            if cur == target {
                                *slot = RED_MAP_TOMBSTONE;
                                m.tombstones += 1;
                                cleared = true;
                            } else if cur > target {
                                *slot = cur - 1;
                            }
                        }
                        if !cleared || m.tombstones > m.entries.len() / 2 {
                            m.index.clear();
                            m.tombstones = 0;
                        }
                    }
                }
                return Ok(removed);
            }
        }
        Ok(RedValue::nil())
    }

    pub fn str_slice_by_key(
        &mut self,
        target: RedValue,
        key: RedValue,
    ) -> Result<RedValue, HeapError> {
        let s = self.str_bytes(target)?.to_string();
        if let Some(HeapObject::Range {
            start,
            end,
            exclusive,
        }) = self.get(key)
        {
            let (start, end, exclusive) = (*start, *end, *exclusive);
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let s_idx = if start < 0 { len + start } else { start };
            if s_idx < 0 || s_idx > len {
                return Ok(RedValue::nil());
            }
            let e_idx = if end < 0 { len + end } else { end };
            let end_excl = if exclusive { e_idx } else { e_idx + 1 };
            if end_excl <= s_idx {
                return self.alloc_str(String::new());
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
        let obj = match self.get(v) {
            Some(o) => o,
            None => return Ok(DetachedValue::Imm(v.0)),
        };
        match obj {
            HeapObject::Float(f) => Ok(DetachedValue::Float(*f)),
            HeapObject::Str(s) => Ok(DetachedValue::Str(s.clone())),
            HeapObject::FrozenBin(b) => Ok(DetachedValue::FrozenBin(Arc::clone(b))),
            HeapObject::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for &item in items {
                    out.push(self.detach_depth(item, depth + 1)?);
                }
                Ok(DetachedValue::Array(out))
            }
            HeapObject::Map(map) => {
                let mut out = Vec::with_capacity(map.entries.len());
                for &(k, val) in &map.entries {
                    out.push((
                        self.detach_depth(k, depth + 1)?,
                        self.detach_depth(val, depth + 1)?,
                    ));
                }
                if map.default_val.0 == RED_NIL {
                    Ok(DetachedValue::Map(out))
                } else {
                    let def = self.detach_depth(map.default_val, depth + 1)?;
                    Ok(DetachedValue::MapWithDefault {
                        entries: out,
                        default_val: Box::new(def),
                    })
                }
            }
            HeapObject::Object { class_id, fields } => {
                let mut out = Vec::with_capacity(fields.len());
                for &(id, val) in fields {
                    out.push((id, self.detach_depth(val, depth + 1)?));
                }
                Ok(DetachedValue::Object {
                    class_id: *class_id,
                    fields: out,
                })
            }
            HeapObject::Closure { slot_id, env } => {
                let mut out = Vec::with_capacity(env.len());
                for &val in env {
                    out.push(self.detach_depth(val, depth + 1)?);
                }
                Ok(DetachedValue::Closure {
                    slot_id: *slot_id,
                    env: out,
                })
            }
            HeapObject::Range {
                start,
                end,
                exclusive,
            } => Ok(DetachedValue::Range {
                start: *start,
                end: *end,
                exclusive: *exclusive,
            }),
            HeapObject::Regex { pattern, flags } => Ok(DetachedValue::Regex {
                pattern: pattern.clone(),
                flags: *flags,
            }),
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
                self.alloc_obj(HeapObject::Object {
                    class_id,
                    fields: out,
                })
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
                self.alloc_obj(HeapObject::Regex { pattern, flags })
            }
        }
    }

    /// Reclaims unreachable heap objects using fast $O(1)$ clear when all
    /// `roots` are immediates, or Cheney copying/compacting GC preserving cycles
    /// when any root is a heap handle. Remaps every handle in `roots` in place
    /// and returns `reclaimed_count`.
    pub fn collect_garbage_roots(&mut self, roots: &mut [RedValue]) -> usize {
        let old_len = self.objects.len();
        if old_len == 0 {
            return 0;
        }
        if !roots.iter().any(|r| r.is_heap_handle()) {
            self.objects.clear();
            if self.objects.capacity() > 1024 {
                self.objects.shrink_to(256);
            }
            return old_len;
        }

        fn copy_val(
            v: RedValue,
            old_objs: &mut [Option<HeapObject>],
            fwd: &mut [u32],
            new_objs: &mut Vec<HeapObject>,
        ) -> RedValue {
            let Some(idx) = v.as_heap_handle() else {
                return v;
            };
            if idx >= old_objs.len() {
                return v;
            }
            if fwd[idx] != u32::MAX {
                return RedValue::from_heap_handle(fwd[idx]);
            }
            let Some(obj) = old_objs[idx].take() else {
                return v;
            };
            let new_idx = new_objs.len() as u32;
            fwd[idx] = new_idx;
            new_objs.push(obj);
            RedValue::from_heap_handle(new_idx)
        }

        let taken = std::mem::take(&mut self.objects);
        let mut old_objs: Vec<Option<HeapObject>> = taken.into_iter().map(Some).collect();
        let mut fwd = vec![u32::MAX; old_len];
        let mut new_objs = Vec::with_capacity(old_len.min(256));

        for root in roots.iter_mut() {
            *root = copy_val(*root, &mut old_objs, &mut fwd, &mut new_objs);
        }
        let mut scan = 0usize;
        while scan < new_objs.len() {
            let mut obj = std::mem::replace(&mut new_objs[scan], HeapObject::Float(0.0));
            match &mut obj {
                HeapObject::Array(items) => {
                    for item in items.iter_mut() {
                        *item = copy_val(*item, &mut old_objs, &mut fwd, &mut new_objs);
                    }
                }
                HeapObject::Map(map) => {
                    for (k, v) in map.entries.iter_mut() {
                        *k = copy_val(*k, &mut old_objs, &mut fwd, &mut new_objs);
                        *v = copy_val(*v, &mut old_objs, &mut fwd, &mut new_objs);
                    }
                    map.default_val =
                        copy_val(map.default_val, &mut old_objs, &mut fwd, &mut new_objs);
                    map.index.clear();
                    map.tombstones = 0;
                }
                HeapObject::Object { fields, .. } => {
                    for (_, v) in fields.iter_mut() {
                        *v = copy_val(*v, &mut old_objs, &mut fwd, &mut new_objs);
                    }
                }
                HeapObject::Closure { env, .. } => {
                    for v in env.iter_mut() {
                        *v = copy_val(*v, &mut old_objs, &mut fwd, &mut new_objs);
                    }
                }
                HeapObject::Str(_)
                | HeapObject::FrozenBin(_)
                | HeapObject::Float(_)
                | HeapObject::Range { .. }
                | HeapObject::Regex { .. } => {}
            }
            new_objs[scan] = obj;
            scan += 1;
        }

        let reclaimed = old_len.saturating_sub(new_objs.len());
        self.objects = new_objs;
        reclaimed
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
