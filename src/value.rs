use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

pub const RED_FALSE: i64 = 0x00;
pub const RED_NIL: i64 = 0x04;
pub const RED_TRUE: i64 = 0x14;
pub const RED_UNDEF: i64 = 0x24;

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

const MAX_ACTOR_OBJECTS: usize = 65_536;
const MAX_ACTOR_WORDS: usize = 4096;
const MAX_VALUE_DEPTH: usize = 64;

/// Tagged 64-bit universal value shared by `RedActor` and `Red IR`.
///
/// Tag encoding (preserves MRI 4.0 immediate layout):
/// - `...1`   : 63-bit signed Fixnum (`(n << 1) | 1`)
/// - `0x00`   : `false`
/// - `0x04`   : `nil`
/// - `0x14`   : `true`
/// - `0x24`   : `undef`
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
    Map(Vec<(RedValue, RedValue)>),
    Object {
        class_id: u32,
        fields: Vec<(u32, RedValue)>,
    },
    Closure {
        slot_id: u32,
        env: Vec<RedValue>,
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
    Object {
        class_id: u32,
        fields: Vec<(u32, DetachedValue)>,
    },
    Closure {
        slot_id: u32,
        env: Vec<DetachedValue>,
    },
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
            DetachedValue::Map(entries) => {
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
        }
    }
}

/// Private share-nothing heap owned exclusively by one actor.
#[derive(Clone, Debug, Default)]
pub struct ActorHeap {
    words: Vec<i64>,
    objects: Vec<HeapObject>,
}

impl ActorHeap {
    pub fn new() -> Self {
        Self::default()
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
        if new_len > MAX_ACTOR_WORDS {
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
        if self.objects.len() >= MAX_ACTOR_OBJECTS {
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
        self.alloc_obj(HeapObject::Float(f))
    }

    pub fn alloc_array(&mut self, items: Vec<RedValue>) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Array(items))
    }

    pub fn alloc_map(&mut self, entries: Vec<(RedValue, RedValue)>) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Map(entries))
    }

    pub fn alloc_object(&mut self, class_id: u32) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Object {
            class_id,
            fields: Vec::new(),
        })
    }

    pub fn alloc_closure(
        &mut self,
        slot_id: u32,
        env: Vec<RedValue>,
    ) -> Result<RedValue, HeapError> {
        self.alloc_obj(HeapObject::Closure { slot_id, env })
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
        if idx >= MAX_ACTOR_OBJECTS {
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

    pub fn map_get(&self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let entries = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(e) => e,
            _ => return Err(HeapError::TypeMismatch),
        };
        for &(k, v) in entries {
            if self.values_equal(k, key) {
                return Ok(v);
            }
        }
        Ok(RedValue::nil())
    }

    pub fn map_set(
        &mut self,
        map: RedValue,
        key: RedValue,
        val: RedValue,
    ) -> Result<RedValue, HeapError> {
        let idx = map.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let len = match self.objects.get(idx).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(e) => e.len(),
            _ => return Err(HeapError::TypeMismatch),
        };
        for pos in 0..len {
            let existing_k = match &self.objects[idx] {
                HeapObject::Map(e) => e[pos].0,
                _ => unreachable!(),
            };
            if self.values_equal(existing_k, key) {
                if let HeapObject::Map(e) = &mut self.objects[idx] {
                    e[pos].1 = val;
                }
                return Ok(val);
            }
        }
        if let HeapObject::Map(e) = &mut self.objects[idx] {
            e.push((key, val));
        }
        Ok(val)
    }

    pub fn map_len(&self, map: RedValue) -> Result<usize, HeapError> {
        match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(e) => Ok(e.len()),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    pub fn obj_get_field(&self, obj: RedValue, field_id: u32) -> Result<RedValue, HeapError> {
        let fields = match self.get(obj).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Object { fields, .. } => fields,
            _ => return Err(HeapError::TypeMismatch),
        };
        for &(id, val) in fields {
            if id == field_id {
                return Ok(val);
            }
        }
        Ok(RedValue::nil())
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
            return true;
        }
        if depth >= MAX_VALUE_DEPTH {
            return false;
        }
        if let (Some(ia), Some(HeapObject::Float(fb))) = (a.as_int(), self.get(b)) {
            return (ia as f64) == *fb;
        }
        if let (Some(HeapObject::Float(fa)), Some(ib)) = (self.get(a), b.as_int()) {
            return *fa == (ib as f64);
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
                    && ma.iter().all(|&(ka, va)| {
                        mb.iter().any(|&(kb, vb)| {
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
        if let Some(obj) = self.get(v) {
            return match obj {
                HeapObject::Float(f) => *f != 0.0,
                HeapObject::Str(s) => !s.is_empty() && s != "0",
                HeapObject::FrozenBin(b) => !b.is_empty() && b.as_ref() != b"0",
                HeapObject::Array(a) => !a.is_empty(),
                HeapObject::Map(m) => !m.is_empty(),
                HeapObject::Object { .. } => true,
                HeapObject::Closure { .. } => true,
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
            HeapObject::Map(entries) => {
                let parts: Vec<String> = entries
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
            HeapObject::Map(entries) => entries.iter().map(|&(k, _)| k).collect(),
            _ => return Err(HeapError::TypeMismatch),
        };
        self.alloc_array(keys)
    }

    pub fn map_values(&mut self, map: RedValue) -> Result<RedValue, HeapError> {
        let vals: Vec<RedValue> = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(entries) => entries.iter().map(|&(_, v)| v).collect(),
            _ => return Err(HeapError::TypeMismatch),
        };
        self.alloc_array(vals)
    }

    pub fn map_has_key(&self, map: RedValue, key: RedValue) -> Result<bool, HeapError> {
        let entries = match self.get(map).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(e) => e,
            _ => return Err(HeapError::TypeMismatch),
        };
        Ok(entries.iter().any(|&(k, _)| self.values_equal(k, key)))
    }

    pub fn map_delete(&mut self, map: RedValue, key: RedValue) -> Result<RedValue, HeapError> {
        let idx = map.as_heap_handle().ok_or(HeapError::InvalidHandle)?;
        let entries_len = match self.objects.get(idx).ok_or(HeapError::InvalidHandle)? {
            HeapObject::Map(e) => e.len(),
            _ => return Err(HeapError::TypeMismatch),
        };
        let mut found_pos = None;
        for pos in 0..entries_len {
            let ek = match &self.objects[idx] {
                HeapObject::Map(e) => e[pos].0,
                _ => unreachable!(),
            };
            if self.values_equal(ek, key) {
                found_pos = Some(pos);
                break;
            }
        }
        if let Some(pos) = found_pos {
            if let HeapObject::Map(e) = &mut self.objects[idx] {
                return Ok(e.remove(pos).1);
            }
        }
        Ok(RedValue::nil())
    }

    pub fn val_empty(&self, v: RedValue) -> Result<bool, HeapError> {
        Ok(self.val_len(v)? == 0)
    }

    pub fn detach(&self, v: RedValue) -> Result<DetachedValue, HeapError> {
        self.detach_depth(v, 0)
    }

    fn detach_depth(&self, v: RedValue, depth: usize) -> Result<DetachedValue, HeapError> {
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
            HeapObject::Map(entries) => {
                let mut out = Vec::with_capacity(entries.len());
                for &(k, val) in entries {
                    out.push((
                        self.detach_depth(k, depth + 1)?,
                        self.detach_depth(val, depth + 1)?,
                    ));
                }
                Ok(DetachedValue::Map(out))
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
                HeapObject::Map(entries) => {
                    for (k, v) in entries.iter_mut() {
                        *k = copy_val(*k, &mut old_objs, &mut fwd, &mut new_objs);
                        *v = copy_val(*v, &mut old_objs, &mut fwd, &mut new_objs);
                    }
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
                HeapObject::Str(_) | HeapObject::FrozenBin(_) | HeapObject::Float(_) => {}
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
