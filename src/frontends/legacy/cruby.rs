use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_long, c_void, CStr};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::actor::{ActorId, ActorSystem};
use crate::dispatch::VmContext;
use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::ir::IrError;
use crate::runtime_lifter::RuntimeCatalog;
use crate::slab::CoatQuality;
use crate::yarv::{
    compile_yarv_for_slot, fix2int, int2fix, parse_yarv_text, ArrayLitItem, YarvError, YarvIseq,
    YarvOp, RUBY_QFALSE, RUBY_QNIL, RUBY_QTRUE, RUBY_QUNDEF,
};

pub type VALUE = usize;
pub type ID = usize;

type DirectFn0 = unsafe extern "C" fn(recv: VALUE) -> VALUE;
type DirectFn1 = unsafe extern "C" fn(recv: VALUE, a: VALUE) -> VALUE;
type DirectFn2 = unsafe extern "C" fn(recv: VALUE, a: VALUE, b: VALUE) -> VALUE;
type DirectFnVararg = unsafe extern "C" fn(argc: c_int, argv: *const VALUE, recv: VALUE) -> VALUE;

extern "C" {
    static rb_cObject: VALUE;
    static rb_cInteger: VALUE;
    static rb_cSymbol: VALUE;
    static rb_cString: VALUE;
    static rb_cArray: VALUE;
    static rb_cHash: VALUE;
    static rb_cNilClass: VALUE;
    static rb_cTrueClass: VALUE;
    static rb_cFalseClass: VALUE;
    fn rb_define_module(name: *const c_char) -> VALUE;
    fn rb_define_module_function(
        klass: VALUE,
        mid: *const c_char,
        func: *const c_void,
        argc: c_int,
    );
    fn rb_define_method(klass: VALUE, mid: *const c_char, func: *const c_void, argc: c_int);
    fn rb_string_value_cstr(ptr: *mut VALUE) -> *const c_char;
    fn rb_intern2(name: *const c_char, len: isize) -> ID;
    fn rb_funcallv(recv: VALUE, mid: ID, argc: c_int, argv: *const VALUE) -> VALUE;
    fn rb_funcallv_public(recv: VALUE, mid: ID, argc: c_int, argv: *const VALUE) -> VALUE;
    fn rb_ivar_get(obj: VALUE, id: ID) -> VALUE;
    fn rb_ivar_set(obj: VALUE, id: ID, val: VALUE) -> VALUE;
    fn rb_ivar_defined(obj: VALUE, name: ID) -> VALUE;
    fn rb_ivar_foreach(
        obj: VALUE,
        func: unsafe extern "C" fn(ID, VALUE, usize) -> c_int,
        arg: usize,
    );
    fn rb_gc_writebarrier(old: VALUE, young: VALUE);
    fn rb_const_defined_at(klass: VALUE, id: ID) -> c_int;
    fn rb_const_get_at(klass: VALUE, id: ID) -> VALUE;
    fn rb_const_get(klass: VALUE, id: ID) -> VALUE;
    fn rb_gc_register_mark_object(object: VALUE);
    fn rb_id2sym(id: ID) -> VALUE;
    fn rb_str_new(ptr: *const c_char, len: c_long) -> VALUE;
    fn rb_str_new_frozen(orig: VALUE) -> VALUE;
    fn rb_str_resurrect(str_val: VALUE) -> VALUE;
    fn rb_str_length(str_val: VALUE) -> VALUE;
    fn rb_str_equal(str1: VALUE, str2: VALUE) -> VALUE;
    fn rb_str_concat(dst: VALUE, src: VALUE) -> VALUE;
    fn rb_str_buf_new(capa: c_long) -> VALUE;
    fn rb_str_buf_append(dst: VALUE, src: VALUE) -> VALUE;
    fn rb_any_to_s(obj: VALUE) -> VALUE;
    fn rb_obj_is_kind_of(obj: VALUE, klass: VALUE) -> VALUE;
    fn rb_obj_freeze(obj: VALUE) -> VALUE;
    fn rb_float_new(d: f64) -> VALUE;
    fn rb_ary_new_from_values(n: c_long, elts: *const VALUE) -> VALUE;
    fn rb_ary_entry(ary: VALUE, off: c_long) -> VALUE;
    fn rb_ary_dup(ary: VALUE) -> VALUE;
    fn rb_ary_push(ary: VALUE, elem: VALUE) -> VALUE;
    fn rb_hash_new_capa(capa: c_long) -> VALUE;
    fn rb_hash_aref(hash: VALUE, key: VALUE) -> VALUE;
    fn rb_hash_lookup2(hash: VALUE, key: VALUE, def: VALUE) -> VALUE;
    fn rb_hash_aset(hash: VALUE, key: VALUE, val: VALUE) -> VALUE;
    fn rb_hash_size_num(hash: VALUE) -> usize;
    fn rb_method_basic_definition_p(klass: VALUE, mid: ID) -> c_int;
    fn rb_method_boundp(klass: VALUE, id: ID, ex: c_int) -> c_int;
    fn rb_mod_ancestors(mod_val: VALUE) -> VALUE;
}

#[repr(C)]
struct RBasic {
    flags: usize,
    klass: VALUE,
}

const RUBY_T_MASK: usize = 0x1f;
const RUBY_T_OBJECT: usize = 0x01;
const RUBY_T_CLASS: usize = 0x02;
const RUBY_T_STRING: usize = 0x05;
const RUBY_T_ICLASS: usize = 0x1c;
const RUBY_FL_FREEZE: usize = 1 << 11;
const ROBJECT_HEAP: usize = 1 << (12 + 4);
const RARRAY_EMBED_FLAG: usize = 1 << (12 + 1);
const RARRAY_EMBED_LEN_SHIFT: usize = 12 + 3;
const RARRAY_EMBED_LEN_MASK: usize = 0x7f << RARRAY_EMBED_LEN_SHIFT;

static CONST_EPOCH: AtomicU64 = AtomicU64::new(1);
static METHOD_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline(always)]
fn is_heap_obj(v: VALUE) -> bool {
    v != 0 && (v & 0x07) == 0
}

#[inline(always)]
unsafe fn recv_class(v: VALUE) -> VALUE {
    if is_heap_obj(v) {
        (*(v as *const RBasic)).klass
    } else if (v & 1) != 0 {
        rb_cInteger
    } else if (v & 0xff) == 0x0c {
        rb_cSymbol
    } else if v == RUBY_QNIL as VALUE {
        rb_cNilClass
    } else if v == RUBY_QTRUE as VALUE {
        rb_cTrueClass
    } else if v == RUBY_QFALSE as VALUE {
        rb_cFalseClass
    } else {
        0
    }
}

#[inline(always)]
unsafe fn rarray_len(ary: VALUE) -> usize {
    let flags = (*(ary as *const RBasic)).flags;
    if (flags & RARRAY_EMBED_FLAG) != 0 {
        (flags & RARRAY_EMBED_LEN_MASK) >> RARRAY_EMBED_LEN_SHIFT
    } else {
        *((ary as *const isize).add(2)) as usize
    }
}

#[inline(always)]
unsafe fn rstring_byte_len(s: VALUE) -> isize {
    *((s as *const isize).add(2))
}

#[inline(always)]
unsafe fn robject_fields_ptr(obj: VALUE, flags: usize) -> *mut VALUE {
    if (flags & ROBJECT_HEAP) != 0 {
        *(obj as *const *mut VALUE).add(2)
    } else {
        (obj as *mut VALUE).add(2)
    }
}

struct IvarEntry {
    id: ID,
    cached_shape: UnsafeCell<[u32; 2]>,
    cached_idx: UnsafeCell<[u32; 2]>,
}

impl IvarEntry {
    fn new(id: ID) -> Self {
        Self {
            id,
            cached_shape: UnsafeCell::new([u32::MAX, u32::MAX]),
            cached_idx: UnsafeCell::new([u32::MAX, u32::MAX]),
        }
    }
}

#[derive(Default)]
struct ConstPathEntry {
    is_absolute: bool,
    owner_chain: Vec<VALUE>,
    ids: Vec<ID>,
    cached_epoch: UnsafeCell<u64>,
    cached_val: UnsafeCell<VALUE>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SendCacheKind {
    #[default]
    Uncached,
    DirectSlot,
    BuiltinHashAref,
    BuiltinHashAset,
    BuiltinHashSize,
    BuiltinHashEmpty,
    BuiltinAryAref,
    BuiltinAryLen,
    BuiltinAryEmpty,
    BuiltinStrLen,
    BuiltinStrBytesize,
    BuiltinStrEmpty,
    BuiltinStrEq,
    BuiltinNilP,
    BuiltinNot,
    BuiltinFreeze,
    BuiltinHashKeyP,
    BuiltinIsAKindOf,
    BuiltinSelf,
    Fallback,
}

#[derive(Clone, Copy)]
struct DirectTarget {
    dispatch_ptr: *const AtomicUsize,
    min_argc: u8,
    expected_argc: u8,
}

struct SendEntry {
    mid: ID,
    argc: u8,
    is_fcall: bool,
    cached_epoch: UnsafeCell<u64>,
    cached_klass: UnsafeCell<VALUE>,
    cached_kind: UnsafeCell<SendCacheKind>,
    cached_dispatch_ptr: UnsafeCell<*const AtomicUsize>,
    cached_min_argc: UnsafeCell<u8>,
    cached_expected_argc: UnsafeCell<u8>,
}

impl SendEntry {
    fn new(mid: ID, argc: u8, is_fcall: bool) -> Self {
        Self {
            mid,
            argc,
            is_fcall,
            cached_epoch: UnsafeCell::new(0),
            cached_klass: UnsafeCell::new(0),
            cached_kind: UnsafeCell::new(SendCacheKind::Uncached),
            cached_dispatch_ptr: UnsafeCell::new(core::ptr::null()),
            cached_min_argc: UnsafeCell::new(0),
            cached_expected_argc: UnsafeCell::new(0),
        }
    }
}

#[derive(Default)]
struct SlotRuntimeTable {
    ivars: Vec<IvarEntry>,
    literals: Vec<VALUE>,
    const_paths: Vec<ConstPathEntry>,
    sends: Vec<SendEntry>,
}

pub struct CrubyRuntimeState {
    slots: Vec<SlotRuntimeTable>,
    arg_stack: UnsafeCell<Vec<VALUE>>,
    extra_args: UnsafeCell<[VALUE; 4]>,
    call_argc: UnsafeCell<u8>,
    direct_targets: UnsafeCell<BTreeMap<(VALUE, ID), DirectTarget>>,
    bop_checked_epoch: UnsafeCell<u64>,
    bop_flags: UnsafeCell<u32>,
    str_ivar_defined: VALUE,
    op_ids: [ID; 9],
    id_length: ID,
    id_size: ID,
    id_empty_p: ID,
    id_nil_p: ID,
    id_not: ID,
    id_succ: ID,
    id_aref: ID,
    id_aset: ID,
    id_bytesize: ID,
    id_freeze: ID,
    id_ltlt: ID,
    id_is_a_p: ID,
    id_kind_of_p: ID,
    id_key_p: ID,
    id_has_key_p: ID,
    id_include_p: ID,
    id_to_s: ID,
    id_to_sym: ID,
    id_intern: ID,
    id_method_defined: ID,
    id_private_method_defined: ID,
    id_protected_method_defined: ID,
}

const BOP_HASH_AREF: u32 = 1 << 0;
const BOP_HASH_ASET: u32 = 1 << 1;
const BOP_HASH_SIZE: u32 = 1 << 2;
const BOP_HASH_LENGTH: u32 = 1 << 3;
const BOP_HASH_EMPTY: u32 = 1 << 4;
const BOP_ARY_AREF: u32 = 1 << 5;
const BOP_ARY_LENGTH: u32 = 1 << 6;
const BOP_ARY_SIZE: u32 = 1 << 7;
const BOP_ARY_EMPTY: u32 = 1 << 8;
const BOP_STR_EQ: u32 = 1 << 9;
const BOP_STR_LENGTH: u32 = 1 << 10;
const BOP_STR_SIZE: u32 = 1 << 11;
const BOP_STR_BYTESIZE: u32 = 1 << 12;
const BOP_STR_EMPTY: u32 = 1 << 13;
const BOP_STR_FREEZE: u32 = 1 << 14;
const BOP_CORE_NIL_P: u32 = 1 << 15;
const BOP_CORE_NOT: u32 = 1 << 16;
const BOP_INT_SUCC: u32 = 1 << 17;
const BOP_HASH_KEY_P: u32 = 1 << 18;
const BOP_ARY_LTLT: u32 = 1 << 19;
const BOP_STR_LTLT: u32 = 1 << 20;
const BOP_STR_TO_S: u32 = 1 << 21;
const BOP_SYM_TO_SYM: u32 = 1 << 22;
const BOP_OBJ_IS_A: u32 = 1 << 23;

unsafe impl Send for CrubyRuntimeState {}
unsafe impl Sync for CrubyRuntimeState {}

impl CrubyRuntimeState {
    unsafe fn new(max_slots: usize) -> Self {
        let intern = |s: &str| rb_intern2(s.as_ptr().cast(), s.len() as isize);
        let op_ids = [
            intern("+"),
            intern("-"),
            intern("*"),
            intern("=="),
            intern("!="),
            intern("<"),
            intern("<="),
            intern(">"),
            intern(">="),
        ];
        let raw_iv = rb_str_new(c"instance-variable".as_ptr(), 17);
        let str_ivar_defined = rb_str_new_frozen(raw_iv);
        rb_gc_register_mark_object(str_ivar_defined);
        Self {
            slots: (0..max_slots)
                .map(|_| SlotRuntimeTable::default())
                .collect(),
            arg_stack: UnsafeCell::new(Vec::with_capacity(64)),
            extra_args: UnsafeCell::new([RUBY_QNIL as VALUE; 4]),
            call_argc: UnsafeCell::new(0),
            direct_targets: UnsafeCell::new(BTreeMap::new()),
            bop_checked_epoch: UnsafeCell::new(0),
            bop_flags: UnsafeCell::new(0),
            str_ivar_defined,
            op_ids,
            id_length: intern("length"),
            id_size: intern("size"),
            id_empty_p: intern("empty?"),
            id_nil_p: intern("nil?"),
            id_not: intern("!"),
            id_succ: intern("succ"),
            id_aref: intern("[]"),
            id_aset: intern("[]="),
            id_bytesize: intern("bytesize"),
            id_freeze: intern("freeze"),
            id_ltlt: intern("<<"),
            id_is_a_p: intern("is_a?"),
            id_kind_of_p: intern("kind_of?"),
            id_key_p: intern("key?"),
            id_has_key_p: intern("has_key?"),
            id_include_p: intern("include?"),
            id_to_s: intern("to_s"),
            id_to_sym: intern("to_sym"),
            id_intern: intern("intern"),
            id_method_defined: intern("method_defined?"),
            id_private_method_defined: intern("private_method_defined?"),
            id_protected_method_defined: intern("protected_method_defined?"),
        }
    }

    #[inline(always)]
    unsafe fn bop_flags(&self) -> u32 {
        let cur = METHOD_EPOCH.load(Ordering::Relaxed);
        if *self.bop_checked_epoch.get() == cur {
            return *self.bop_flags.get();
        }
        self.refresh_bop_flags(cur)
    }

    #[cold]
    unsafe fn refresh_bop_flags(&self, epoch: u64) -> u32 {
        let mut f = 0u32;
        if rb_method_basic_definition_p(rb_cHash, self.id_aref) != 0 {
            f |= BOP_HASH_AREF;
        }
        if rb_method_basic_definition_p(rb_cHash, self.id_aset) != 0 {
            f |= BOP_HASH_ASET;
        }
        if rb_method_basic_definition_p(rb_cHash, self.id_size) != 0 {
            f |= BOP_HASH_SIZE;
        }
        if rb_method_basic_definition_p(rb_cHash, self.id_length) != 0 {
            f |= BOP_HASH_LENGTH;
        }
        if rb_method_basic_definition_p(rb_cHash, self.id_empty_p) != 0 {
            f |= BOP_HASH_EMPTY;
        }
        if rb_method_basic_definition_p(rb_cArray, self.id_aref) != 0 {
            f |= BOP_ARY_AREF;
        }
        if rb_method_basic_definition_p(rb_cArray, self.id_length) != 0 {
            f |= BOP_ARY_LENGTH;
        }
        if rb_method_basic_definition_p(rb_cArray, self.id_size) != 0 {
            f |= BOP_ARY_SIZE;
        }
        if rb_method_basic_definition_p(rb_cArray, self.id_empty_p) != 0 {
            f |= BOP_ARY_EMPTY;
        }
        if rb_method_basic_definition_p(rb_cString, self.op_ids[3]) != 0 {
            f |= BOP_STR_EQ;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_length) != 0 {
            f |= BOP_STR_LENGTH;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_size) != 0 {
            f |= BOP_STR_SIZE;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_bytesize) != 0 {
            f |= BOP_STR_BYTESIZE;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_empty_p) != 0 {
            f |= BOP_STR_EMPTY;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_freeze) != 0 {
            f |= BOP_STR_FREEZE;
        }
        if rb_method_basic_definition_p(rb_cNilClass, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cTrueClass, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cFalseClass, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cInteger, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cSymbol, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cString, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cArray, self.id_nil_p) != 0
            && rb_method_basic_definition_p(rb_cHash, self.id_nil_p) != 0
        {
            f |= BOP_CORE_NIL_P;
        }
        if rb_method_basic_definition_p(rb_cNilClass, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cTrueClass, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cFalseClass, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cInteger, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cSymbol, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cString, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cArray, self.id_not) != 0
            && rb_method_basic_definition_p(rb_cHash, self.id_not) != 0
        {
            f |= BOP_CORE_NOT;
        }
        if rb_method_basic_definition_p(rb_cInteger, self.id_succ) != 0 {
            f |= BOP_INT_SUCC;
        }
        if rb_method_basic_definition_p(rb_cHash, self.id_key_p) != 0
            && rb_method_basic_definition_p(rb_cHash, self.id_has_key_p) != 0
            && rb_method_basic_definition_p(rb_cHash, self.id_include_p) != 0
        {
            f |= BOP_HASH_KEY_P;
        }
        if rb_method_basic_definition_p(rb_cArray, self.id_ltlt) != 0 {
            f |= BOP_ARY_LTLT;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_ltlt) != 0 {
            f |= BOP_STR_LTLT;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_to_s) != 0 {
            f |= BOP_STR_TO_S;
        }
        if rb_method_basic_definition_p(rb_cSymbol, self.id_to_sym) != 0
            && rb_method_basic_definition_p(rb_cSymbol, self.id_intern) != 0
        {
            f |= BOP_SYM_TO_SYM;
        }
        if rb_method_basic_definition_p(rb_cString, self.id_is_a_p) != 0
            && rb_method_basic_definition_p(rb_cArray, self.id_is_a_p) != 0
            && rb_method_basic_definition_p(rb_cHash, self.id_is_a_p) != 0
            && rb_method_basic_definition_p(rb_cInteger, self.id_is_a_p) != 0
            && rb_method_basic_definition_p(rb_cSymbol, self.id_is_a_p) != 0
            && rb_method_basic_definition_p(rb_cString, self.id_kind_of_p) != 0
        {
            f |= BOP_OBJ_IS_A;
        }
        *self.bop_flags.get() = f;
        *self.bop_checked_epoch.get() = epoch;
        f
    }
}

struct EngineHolder {
    engine: Box<CodeKvEngine>,
    runtime: Box<CrubyRuntimeState>,
}

struct Registry {
    next_handle: u32,
    engines: BTreeMap<u32, EngineHolder>,
    actor_systems: BTreeMap<u32, Arc<ActorSystem>>,
    ids: Vec<ID>,
}

impl Registry {
    fn new() -> Self {
        Self {
            next_handle: 1,
            engines: BTreeMap::new(),
            actor_systems: BTreeMap::new(),
            ids: Vec::new(),
        }
    }
}

const MAX_DIRECT_SLOTS: usize = 1024;

struct DirectSlotEntry {
    handle: AtomicU32,
    slot_id: AtomicU32,
    dispatch_ptr: AtomicPtr<AtomicUsize>,
    dispatch_base: AtomicPtr<AtomicUsize>,
    rt_helpers: AtomicPtr<usize>,
    runtime_data: AtomicPtr<c_void>,
    klass_val: AtomicUsize,
    pub_mid: AtomicUsize,
    orig_mid: AtomicUsize,
    min_argc: AtomicU8,
    expected_argc: AtomicU8,
}

impl DirectSlotEntry {
    const fn empty() -> Self {
        Self {
            handle: AtomicU32::new(0),
            slot_id: AtomicU32::new(0),
            dispatch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            dispatch_base: AtomicPtr::new(core::ptr::null_mut()),
            rt_helpers: AtomicPtr::new(core::ptr::null_mut()),
            runtime_data: AtomicPtr::new(core::ptr::null_mut()),
            klass_val: AtomicUsize::new(0),
            pub_mid: AtomicUsize::new(0),
            orig_mid: AtomicUsize::new(0),
            min_argc: AtomicU8::new(0),
            expected_argc: AtomicU8::new(0),
        }
    }
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY_DIRECT_SLOT: DirectSlotEntry = DirectSlotEntry::empty();
static DIRECT_SLOTS: [DirectSlotEntry; MAX_DIRECT_SLOTS] = [EMPTY_DIRECT_SLOT; MAX_DIRECT_SLOTS];

#[inline(never)]
unsafe fn call_direct_fixed(idx: usize, recv: VALUE, a: VALUE, b: VALUE, arity: c_int) -> VALUE {
    let entry = &DIRECT_SLOTS[idx];
    let slot_ptr = entry.dispatch_ptr.load(Ordering::Acquire);
    if !slot_ptr.is_null() {
        let fn_addr = (*slot_ptr).load(Ordering::Acquire);
        let mut ctx = VmContext {
            dispatch_base: entry.dispatch_base.load(Ordering::Relaxed),
            rt_helpers: entry.rt_helpers.load(Ordering::Relaxed),
            interp_hits: 0,
            fallback_value: RUBY_QUNDEF,
            deopt_trampoline: crate::dispatch::default_interpreter_trampoline as *const () as usize,
            self_val: recv as i64,
            runtime_data: entry.runtime_data.load(Ordering::Relaxed),
            reductions: i64::MAX / 2,
            yield_trampoline: crate::dispatch::default_yield_trampoline as *const () as usize,
        };
        let func = core::mem::transmute::<usize, crate::dispatch::SlotFn>(fn_addr);
        let res = func(&mut ctx as *mut VmContext, a as i64, b as i64);
        if res != RUBY_QUNDEF {
            return res as VALUE;
        }
    }
    call_direct_fallback(entry, recv, a, b, arity)
}

#[cold]
unsafe fn call_direct_fallback(
    entry: &DirectSlotEntry,
    recv: VALUE,
    a: VALUE,
    b: VALUE,
    arity: c_int,
) -> VALUE {
    let orig_mid = entry.orig_mid.load(Ordering::Relaxed);
    let argv = [a, b];
    rb_funcallv(recv, orig_mid, arity, argv.as_ptr())
}

#[inline(never)]
unsafe fn call_direct_vararg(idx: usize, argc: c_int, argv: *const VALUE, recv: VALUE) -> VALUE {
    let entry = &DIRECT_SLOTS[idx];
    let slot_ptr = entry.dispatch_ptr.load(Ordering::Acquire);
    let orig_mid = entry.orig_mid.load(Ordering::Relaxed);
    let min_exp = entry.min_argc.load(Ordering::Relaxed) as c_int;
    let max_exp = entry.expected_argc.load(Ordering::Relaxed) as c_int;

    if slot_ptr.is_null() || argc < min_exp || argc > max_exp {
        return rb_funcallv(recv, orig_mid, argc, argv);
    }

    let fn_addr = (*slot_ptr).load(Ordering::Acquire);
    let a = if argc >= 1 { *argv } else { RUBY_QNIL as VALUE };
    let b = if argc >= 2 {
        *argv.add(1)
    } else {
        RUBY_QNIL as VALUE
    };
    let rt_data = entry.runtime_data.load(Ordering::Relaxed);
    let rt = &*(rt_data as *const CrubyRuntimeState);
    *rt.call_argc.get() = argc as u8;
    if argc > 2 {
        let extra = &mut *rt.extra_args.get();
        let n_extra = (argc - 2) as usize;
        for i in 0..n_extra {
            extra[i] = *argv.add(2 + i);
        }
    }

    let mut ctx = VmContext {
        dispatch_base: entry.dispatch_base.load(Ordering::Relaxed),
        rt_helpers: entry.rt_helpers.load(Ordering::Relaxed),
        interp_hits: 0,
        fallback_value: RUBY_QUNDEF,
        deopt_trampoline: crate::dispatch::default_interpreter_trampoline as *const () as usize,
        self_val: recv as i64,
        runtime_data: rt_data,
        reductions: i64::MAX / 2,
        yield_trampoline: crate::dispatch::default_yield_trampoline as *const () as usize,
    };
    let func = core::mem::transmute::<usize, crate::dispatch::SlotFn>(fn_addr);
    let res = func(&mut ctx as *mut VmContext, a as i64, b as i64);
    if res != RUBY_QUNDEF {
        return res as VALUE;
    }

    rb_funcallv(recv, orig_mid, argc, argv)
}

unsafe extern "C" fn direct_entry0<const IDX: usize>(recv: VALUE) -> VALUE {
    call_direct_fixed(IDX, recv, RUBY_QNIL as VALUE, RUBY_QNIL as VALUE, 0)
}

unsafe extern "C" fn direct_entry1<const IDX: usize>(recv: VALUE, a: VALUE) -> VALUE {
    call_direct_fixed(IDX, recv, a, RUBY_QNIL as VALUE, 1)
}

unsafe extern "C" fn direct_entry2<const IDX: usize>(recv: VALUE, a: VALUE, b: VALUE) -> VALUE {
    call_direct_fixed(IDX, recv, a, b, 2)
}

unsafe extern "C" fn direct_entry_vararg<const IDX: usize>(
    argc: c_int,
    argv: *const VALUE,
    recv: VALUE,
) -> VALUE {
    call_direct_vararg(IDX, argc, argv, recv)
}

macro_rules! direct_fn_table_64 {
    ($fn_name:ident, $base:expr) => {
        [
            $fn_name::<{ $base + 0 }>,
            $fn_name::<{ $base + 1 }>,
            $fn_name::<{ $base + 2 }>,
            $fn_name::<{ $base + 3 }>,
            $fn_name::<{ $base + 4 }>,
            $fn_name::<{ $base + 5 }>,
            $fn_name::<{ $base + 6 }>,
            $fn_name::<{ $base + 7 }>,
            $fn_name::<{ $base + 8 }>,
            $fn_name::<{ $base + 9 }>,
            $fn_name::<{ $base + 10 }>,
            $fn_name::<{ $base + 11 }>,
            $fn_name::<{ $base + 12 }>,
            $fn_name::<{ $base + 13 }>,
            $fn_name::<{ $base + 14 }>,
            $fn_name::<{ $base + 15 }>,
            $fn_name::<{ $base + 16 }>,
            $fn_name::<{ $base + 17 }>,
            $fn_name::<{ $base + 18 }>,
            $fn_name::<{ $base + 19 }>,
            $fn_name::<{ $base + 20 }>,
            $fn_name::<{ $base + 21 }>,
            $fn_name::<{ $base + 22 }>,
            $fn_name::<{ $base + 23 }>,
            $fn_name::<{ $base + 24 }>,
            $fn_name::<{ $base + 25 }>,
            $fn_name::<{ $base + 26 }>,
            $fn_name::<{ $base + 27 }>,
            $fn_name::<{ $base + 28 }>,
            $fn_name::<{ $base + 29 }>,
            $fn_name::<{ $base + 30 }>,
            $fn_name::<{ $base + 31 }>,
            $fn_name::<{ $base + 32 }>,
            $fn_name::<{ $base + 33 }>,
            $fn_name::<{ $base + 34 }>,
            $fn_name::<{ $base + 35 }>,
            $fn_name::<{ $base + 36 }>,
            $fn_name::<{ $base + 37 }>,
            $fn_name::<{ $base + 38 }>,
            $fn_name::<{ $base + 39 }>,
            $fn_name::<{ $base + 40 }>,
            $fn_name::<{ $base + 41 }>,
            $fn_name::<{ $base + 42 }>,
            $fn_name::<{ $base + 43 }>,
            $fn_name::<{ $base + 44 }>,
            $fn_name::<{ $base + 45 }>,
            $fn_name::<{ $base + 46 }>,
            $fn_name::<{ $base + 47 }>,
            $fn_name::<{ $base + 48 }>,
            $fn_name::<{ $base + 49 }>,
            $fn_name::<{ $base + 50 }>,
            $fn_name::<{ $base + 51 }>,
            $fn_name::<{ $base + 52 }>,
            $fn_name::<{ $base + 53 }>,
            $fn_name::<{ $base + 54 }>,
            $fn_name::<{ $base + 55 }>,
            $fn_name::<{ $base + 56 }>,
            $fn_name::<{ $base + 57 }>,
            $fn_name::<{ $base + 58 }>,
            $fn_name::<{ $base + 59 }>,
            $fn_name::<{ $base + 60 }>,
            $fn_name::<{ $base + 61 }>,
            $fn_name::<{ $base + 62 }>,
            $fn_name::<{ $base + 63 }>,
        ]
    };
}

macro_rules! direct_fn_table_1024 {
    ($mod_name:ident, $fn_ty:ty, $fn_name:ident) => {
        mod $mod_name {
            use super::*;
            pub static T0: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 0);
            pub static T1: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 64);
            pub static T2: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 128);
            pub static T3: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 192);
            pub static T4: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 256);
            pub static T5: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 320);
            pub static T6: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 384);
            pub static T7: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 448);
            pub static T8: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 512);
            pub static T9: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 576);
            pub static T10: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 640);
            pub static T11: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 704);
            pub static T12: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 768);
            pub static T13: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 832);
            pub static T14: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 896);
            pub static T15: [$fn_ty; 64] = direct_fn_table_64!($fn_name, 960);
            pub fn get(idx: usize) -> *const c_void {
                let f: $fn_ty = match idx / 64 {
                    0 => T0[idx % 64],
                    1 => T1[idx % 64],
                    2 => T2[idx % 64],
                    3 => T3[idx % 64],
                    4 => T4[idx % 64],
                    5 => T5[idx % 64],
                    6 => T6[idx % 64],
                    7 => T7[idx % 64],
                    8 => T8[idx % 64],
                    9 => T9[idx % 64],
                    10 => T10[idx % 64],
                    11 => T11[idx % 64],
                    12 => T12[idx % 64],
                    13 => T13[idx % 64],
                    14 => T14[idx % 64],
                    15 => T15[idx % 64],
                    _ => unreachable!(),
                };
                f as *const c_void
            }
        }
    };
}

direct_fn_table_1024!(tramp_fixed0, DirectFn0, direct_entry0);
direct_fn_table_1024!(tramp_fixed1, DirectFn1, direct_entry1);
direct_fn_table_1024!(tramp_fixed2, DirectFn2, direct_entry2);
direct_fn_table_1024!(tramp_vararg, DirectFnVararg, direct_entry_vararg);

fn direct_trampoline_ptr(kind: u8, idx: usize) -> *const c_void {
    match kind {
        0 => tramp_fixed0::get(idx),
        1 => tramp_fixed1::get(idx),
        2 => tramp_fixed2::get(idx),
        _ => tramp_vararg::get(idx),
    }
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
static MRI_RUNTIME: OnceLock<RuntimeCatalog> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::new()))
}

fn mri_runtime() -> &'static RuntimeCatalog {
    MRI_RUNTIME.get_or_init(|| RuntimeCatalog::mri_builtin().expect("failed to lift mri_runtime.c"))
}

#[inline(always)]
unsafe fn rt_state<'a>(ctx: *mut VmContext) -> &'a CrubyRuntimeState {
    &*((*ctx).runtime_data as *const CrubyRuntimeState)
}

#[inline(always)]
fn unpack_key(key: i64) -> (usize, usize) {
    let u = key as u64;
    ((u >> 16) as usize, (u & 0xFFFF) as usize)
}

struct IvarProbe {
    target: ID,
    idx: u32,
    found: u32,
}

unsafe extern "C" fn ivar_probe_cb(key: ID, _val: VALUE, arg: usize) -> c_int {
    let st = &mut *(arg as *mut IvarProbe);
    if key == st.target {
        st.found = st.idx;
        return 1; // ST_STOP
    }
    st.idx += 1;
    0 // ST_CONTINUE
}

#[cold]
unsafe fn cache_ivar_shape(
    entry: &IvarEntry,
    obj: VALUE,
    flags: usize,
    shape: u32,
    expected_val: VALUE,
) {
    let mut probe = IvarProbe {
        target: entry.id,
        idx: 0,
        found: u32::MAX,
    };
    rb_ivar_foreach(obj, ivar_probe_cb, (&mut probe as *mut IvarProbe) as usize);
    if probe.found != u32::MAX {
        let fields = robject_fields_ptr(obj, flags);
        if *fields.add(probe.found as usize) == expected_val {
            let shapes = &mut *entry.cached_shape.get();
            let idxs = &mut *entry.cached_idx.get();
            if shapes[0] == u32::MAX || shapes[0] == shape {
                shapes[0] = shape;
                idxs[0] = probe.found;
            } else {
                shapes[1] = shapes[0];
                idxs[1] = idxs[0];
                shapes[0] = shape;
                idxs[0] = probe.found;
            }
        }
    }
}

unsafe extern "C" fn helper_ivar_get(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let entry = &rt.slots[slot_id].ivars[idx];
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let flags = (*(obj as *const RBasic)).flags;
        if (flags & RUBY_T_MASK) == RUBY_T_OBJECT {
            let shape = (flags >> 32) as u32;
            let shapes = &*entry.cached_shape.get();
            let idxs = &*entry.cached_idx.get();
            let hit_idx = if shapes[0] == shape {
                idxs[0]
            } else if shapes[1] == shape {
                idxs[1]
            } else {
                u32::MAX
            };
            if hit_idx != u32::MAX {
                let v = *robject_fields_ptr(obj, flags).add(hit_idx as usize);
                return if v == RUBY_QUNDEF as VALUE {
                    RUBY_QNIL
                } else {
                    v as i64
                };
            }
            let val = rb_ivar_get(obj, entry.id);
            if rb_ivar_defined(obj, entry.id) == RUBY_QTRUE as VALUE {
                cache_ivar_shape(entry, obj, flags, shape, val);
            }
            return val as i64;
        }
    }
    rb_ivar_get(obj, entry.id) as i64
}

unsafe extern "C" fn helper_ivar_set(ctx: *mut VmContext, val: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let entry = &rt.slots[slot_id].ivars[idx];
    let obj = (*ctx).self_val as VALUE;
    if is_heap_obj(obj) {
        let flags = (*(obj as *const RBasic)).flags;
        if (flags & (RUBY_T_MASK | RUBY_FL_FREEZE)) == RUBY_T_OBJECT {
            let shape = (flags >> 32) as u32;
            let shapes = &*entry.cached_shape.get();
            let idxs = &*entry.cached_idx.get();
            let hit_idx = if shapes[0] == shape {
                idxs[0]
            } else if shapes[1] == shape {
                idxs[1]
            } else {
                u32::MAX
            };
            if hit_idx != u32::MAX {
                *robject_fields_ptr(obj, flags).add(hit_idx as usize) = val as VALUE;
                if is_heap_obj(val as VALUE) {
                    rb_gc_writebarrier(obj, val as VALUE);
                }
                return val;
            }
            rb_ivar_set(obj, entry.id, val as VALUE);
            let new_flags = (*(obj as *const RBasic)).flags;
            let new_shape = (new_flags >> 32) as u32;
            if (new_flags & (RUBY_T_MASK | RUBY_FL_FREEZE)) == RUBY_T_OBJECT {
                cache_ivar_shape(entry, obj, new_flags, new_shape, val as VALUE);
            }
            return val;
        }
    }
    rb_ivar_set(obj, entry.id, val as VALUE);
    val
}

unsafe extern "C" fn helper_const_get(ctx: *mut VmContext, key: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let entry = &rt.slots[slot_id].const_paths[idx];
    let epoch = CONST_EPOCH.load(Ordering::Relaxed);
    if *entry.cached_epoch.get() == epoch {
        let v = *entry.cached_val.get();
        if v != 0 {
            return v as i64;
        }
    }
    let first_id = entry.ids[0];
    let mut cur = if entry.is_absolute {
        rb_const_get(rb_cObject, first_id)
    } else {
        let mut found: Option<VALUE> = None;
        for &cand in &entry.owner_chain {
            if rb_const_defined_at(cand, first_id) != 0 {
                found = Some(rb_const_get_at(cand, first_id));
                break;
            }
        }
        match found {
            Some(v) => v,
            None => rb_const_get(entry.owner_chain[0], first_id),
        }
    };
    for &id in &entry.ids[1..] {
        cur = rb_const_get(cur, id);
    }
    if *entry.cached_val.get() != cur {
        rb_gc_register_mark_object(cur);
        *entry.cached_val.get() = cur;
    }
    *entry.cached_epoch.get() = epoch;
    cur as i64
}

unsafe extern "C" fn helper_literal(ctx: *mut VmContext, key: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    rt.slots[slot_id].literals[idx] as i64
}

unsafe extern "C" fn helper_putstring(ctx: *mut VmContext, key: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    rb_str_resurrect(rt.slots[slot_id].literals[idx]) as i64
}

#[cold]
unsafe fn resolve_direct_target(
    rt: &CrubyRuntimeState,
    klass: VALUE,
    mid: ID,
) -> Option<DirectTarget> {
    let targets = &*rt.direct_targets.get();
    if let Some(&t) = targets.get(&(klass, mid)) {
        return Some(t);
    }
    if targets.is_empty() || !is_heap_obj(klass) {
        return None;
    }
    let ty = (*(klass as *const RBasic)).flags & RUBY_T_MASK;
    if ty != RUBY_T_CLASS && ty != RUBY_T_ICLASS {
        return None;
    }
    if rb_method_boundp(klass, mid, 0) == 0 {
        return None;
    }
    let ancs = rb_mod_ancestors(klass);
    let len = rarray_len(ancs);
    let mid_sym = rb_id2sym(mid);
    let args = [mid_sym, RUBY_QFALSE as VALUE];
    for i in 0..len {
        let anc = rb_ary_entry(ancs, i as c_long);
        let defined = rb_funcallv(anc, rt.id_method_defined, 2, args.as_ptr())
            == (RUBY_QTRUE as VALUE)
            || rb_funcallv(anc, rt.id_private_method_defined, 2, args.as_ptr())
                == (RUBY_QTRUE as VALUE)
            || rb_funcallv(anc, rt.id_protected_method_defined, 2, args.as_ptr())
                == (RUBY_QTRUE as VALUE);
        if defined {
            return targets.get(&(anc, mid)).copied();
        }
    }
    None
}

#[cold]
unsafe fn fill_send_cache(rt: &CrubyRuntimeState, send: &SendEntry, klass: VALUE, epoch: u64) {
    let mut kind = SendCacheKind::Fallback;
    if let Some(t) = resolve_direct_target(rt, klass, send.mid) {
        if send.argc >= t.min_argc && send.argc <= t.expected_argc {
            kind = SendCacheKind::DirectSlot;
            *send.cached_dispatch_ptr.get() = t.dispatch_ptr;
            *send.cached_min_argc.get() = t.min_argc;
            *send.cached_expected_argc.get() = t.expected_argc;
        }
    } else {
        let bops = rt.bop_flags();
        if klass == rb_cHash {
            if send.mid == rt.id_aref && send.argc == 1 && (bops & BOP_HASH_AREF) != 0 {
                kind = SendCacheKind::BuiltinHashAref;
            } else if send.mid == rt.id_aset && send.argc == 2 && (bops & BOP_HASH_ASET) != 0 {
                kind = SendCacheKind::BuiltinHashAset;
            } else if ((send.mid == rt.id_size && (bops & BOP_HASH_SIZE) != 0)
                || (send.mid == rt.id_length && (bops & BOP_HASH_LENGTH) != 0))
                && send.argc == 0
            {
                kind = SendCacheKind::BuiltinHashSize;
            } else if send.mid == rt.id_empty_p && send.argc == 0 && (bops & BOP_HASH_EMPTY) != 0 {
                kind = SendCacheKind::BuiltinHashEmpty;
            } else if (send.mid == rt.id_key_p
                || send.mid == rt.id_has_key_p
                || send.mid == rt.id_include_p)
                && send.argc == 1
                && (bops & BOP_HASH_KEY_P) != 0
            {
                kind = SendCacheKind::BuiltinHashKeyP;
            }
        } else if klass == rb_cArray {
            if send.mid == rt.id_aref && send.argc == 1 && (bops & BOP_ARY_AREF) != 0 {
                kind = SendCacheKind::BuiltinAryAref;
            } else if ((send.mid == rt.id_length && (bops & BOP_ARY_LENGTH) != 0)
                || (send.mid == rt.id_size && (bops & BOP_ARY_SIZE) != 0))
                && send.argc == 0
            {
                kind = SendCacheKind::BuiltinAryLen;
            } else if send.mid == rt.id_empty_p && send.argc == 0 && (bops & BOP_ARY_EMPTY) != 0 {
                kind = SendCacheKind::BuiltinAryEmpty;
            }
        } else if klass == rb_cString {
            if send.mid == rt.id_bytesize && send.argc == 0 && (bops & BOP_STR_BYTESIZE) != 0 {
                kind = SendCacheKind::BuiltinStrBytesize;
            } else if ((send.mid == rt.id_length && (bops & BOP_STR_LENGTH) != 0)
                || (send.mid == rt.id_size && (bops & BOP_STR_SIZE) != 0))
                && send.argc == 0
            {
                kind = SendCacheKind::BuiltinStrLen;
            } else if send.mid == rt.id_empty_p && send.argc == 0 && (bops & BOP_STR_EMPTY) != 0 {
                kind = SendCacheKind::BuiltinStrEmpty;
            } else if send.mid == rt.op_ids[3] && send.argc == 1 && (bops & BOP_STR_EQ) != 0 {
                kind = SendCacheKind::BuiltinStrEq;
            } else if send.mid == rt.id_freeze && send.argc == 0 && (bops & BOP_STR_FREEZE) != 0 {
                kind = SendCacheKind::BuiltinFreeze;
            } else if send.mid == rt.id_to_s && send.argc == 0 && (bops & BOP_STR_TO_S) != 0 {
                kind = SendCacheKind::BuiltinSelf;
            }
        } else if klass == rb_cSymbol
            && (send.mid == rt.id_to_sym || send.mid == rt.id_intern)
            && send.argc == 0
            && (bops & BOP_SYM_TO_SYM) != 0
        {
            kind = SendCacheKind::BuiltinSelf;
        }
        if kind == SendCacheKind::Fallback
            && send.argc == 1
            && (send.mid == rt.id_is_a_p || send.mid == rt.id_kind_of_p)
            && (bops & BOP_OBJ_IS_A) != 0
            && (klass == rb_cString
                || klass == rb_cArray
                || klass == rb_cHash
                || klass == rb_cInteger
                || klass == rb_cSymbol)
        {
            kind = SendCacheKind::BuiltinIsAKindOf;
        }
        if kind == SendCacheKind::Fallback
            && send.argc == 0
            && (klass == rb_cNilClass
                || klass == rb_cTrueClass
                || klass == rb_cFalseClass
                || klass == rb_cInteger
                || klass == rb_cSymbol
                || klass == rb_cString
                || klass == rb_cArray
                || klass == rb_cHash)
        {
            if send.mid == rt.id_nil_p && (bops & BOP_CORE_NIL_P) != 0 {
                kind = SendCacheKind::BuiltinNilP;
            } else if send.mid == rt.id_not && (bops & BOP_CORE_NOT) != 0 {
                kind = SendCacheKind::BuiltinNot;
            }
        }
    }
    *send.cached_klass.get() = klass;
    *send.cached_kind.get() = kind;
    *send.cached_epoch.get() = epoch;
}

#[inline(always)]
unsafe fn invoke_direct_slot(
    ctx: *mut VmContext,
    dispatch_ptr: *const AtomicUsize,
    recv: i64,
    a0: i64,
    a1: i64,
) -> i64 {
    let fn_addr = (*dispatch_ptr).load(Ordering::Acquire);
    let prev_self = (*ctx).self_val;
    (*ctx).self_val = recv;
    let func = core::mem::transmute::<usize, crate::dispatch::SlotFn>(fn_addr);
    let res = func(ctx, a0, a1);
    (*ctx).self_val = prev_self;
    res
}

unsafe extern "C" fn helper_send0(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let send = &rt.slots[slot_id].sends[idx];
    let obj = recv as VALUE;
    let klass = recv_class(obj);
    if klass != 0 {
        let epoch = METHOD_EPOCH.load(Ordering::Relaxed);
        if *send.cached_klass.get() != klass || *send.cached_epoch.get() != epoch {
            fill_send_cache(rt, send, klass, epoch);
        }
        match *send.cached_kind.get() {
            SendCacheKind::DirectSlot => {
                *rt.call_argc.get() = 0;
                let res = invoke_direct_slot(
                    ctx,
                    *send.cached_dispatch_ptr.get(),
                    recv,
                    RUBY_QNIL,
                    RUBY_QNIL,
                );
                if res != RUBY_QUNDEF {
                    return res;
                }
            }
            SendCacheKind::BuiltinSelf => {
                return recv;
            }
            SendCacheKind::BuiltinHashSize => {
                return int2fix(rb_hash_size_num(obj) as i64);
            }
            SendCacheKind::BuiltinHashEmpty => {
                return if rb_hash_size_num(obj) == 0 {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinAryLen => {
                return int2fix(rarray_len(obj) as i64);
            }
            SendCacheKind::BuiltinAryEmpty => {
                return if rarray_len(obj) == 0 {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinStrBytesize => {
                return int2fix(rstring_byte_len(obj) as i64);
            }
            SendCacheKind::BuiltinStrLen => {
                return rb_str_length(obj) as i64;
            }
            SendCacheKind::BuiltinStrEmpty => {
                return if rstring_byte_len(obj) == 0 {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinNilP => {
                return if recv == RUBY_QNIL {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinNot => {
                return if (recv & !RUBY_QNIL) == 0 {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinFreeze => {
                let flags = (*(obj as *const RBasic)).flags;
                if (flags & RUBY_FL_FREEZE) != 0 {
                    return recv;
                }
                return rb_obj_freeze(obj) as i64;
            }
            _ => {}
        }
    }
    if send.is_fcall {
        rb_funcallv(obj, send.mid, 0, core::ptr::null()) as i64
    } else {
        rb_funcallv_public(obj, send.mid, 0, core::ptr::null()) as i64
    }
}

unsafe extern "C" fn helper_push_arg(ctx: *mut VmContext, arg: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    (*rt.arg_stack.get()).push(arg as VALUE);
    0
}

unsafe fn pop_args_to_buf(rt: &CrubyRuntimeState, count: usize, buf: &mut [VALUE; 16]) {
    let stk = &mut *rt.arg_stack.get();
    let start = stk.len() - count;
    for (i, dst) in buf.iter_mut().take(count).enumerate() {
        *dst = stk[start + i];
    }
    stk.truncate(start);
}

unsafe extern "C" fn helper_send_n(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let send = &rt.slots[slot_id].sends[idx];
    let count = send.argc as usize;
    let mut argv = [0usize; 16];
    pop_args_to_buf(rt, count, &mut argv);
    let obj = recv as VALUE;
    let klass = recv_class(obj);
    if klass != 0 {
        let epoch = METHOD_EPOCH.load(Ordering::Relaxed);
        if *send.cached_klass.get() != klass || *send.cached_epoch.get() != epoch {
            fill_send_cache(rt, send, klass, epoch);
        }
        match *send.cached_kind.get() {
            SendCacheKind::DirectSlot if count <= 6 => {
                let a0 = if count >= 1 {
                    argv[0] as i64
                } else {
                    RUBY_QNIL
                };
                let a1 = if count >= 2 {
                    argv[1] as i64
                } else {
                    RUBY_QNIL
                };
                *rt.call_argc.get() = count as u8;
                if count > 2 {
                    let extra = &mut *rt.extra_args.get();
                    for i in 0..(count - 2) {
                        extra[i] = argv[2 + i];
                    }
                }
                let res = invoke_direct_slot(ctx, *send.cached_dispatch_ptr.get(), recv, a0, a1);
                if res != RUBY_QUNDEF {
                    return res;
                }
            }
            SendCacheKind::BuiltinHashAref => {
                return rb_hash_aref(obj, argv[0]) as i64;
            }
            SendCacheKind::BuiltinHashAset => {
                return rb_hash_aset(obj, argv[0], argv[1]) as i64;
            }
            SendCacheKind::BuiltinHashKeyP => {
                return if rb_hash_lookup2(obj, argv[0], RUBY_QUNDEF as VALUE)
                    != RUBY_QUNDEF as VALUE
                {
                    RUBY_QTRUE
                } else {
                    RUBY_QFALSE
                };
            }
            SendCacheKind::BuiltinAryAref if (argv[0] & 1) != 0 => {
                return rb_ary_entry(obj, ((argv[0] as i64) >> 1) as c_long) as i64;
            }
            SendCacheKind::BuiltinStrEq if recv_class(argv[0]) == rb_cString => {
                return rb_str_equal(obj, argv[0]) as i64;
            }
            SendCacheKind::BuiltinIsAKindOf => {
                return rb_obj_is_kind_of(obj, argv[0]) as i64;
            }
            _ => {}
        }
    }
    if send.is_fcall {
        rb_funcallv(obj, send.mid, count as c_int, argv.as_ptr()) as i64
    } else {
        rb_funcallv_public(obj, send.mid, count as c_int, argv.as_ptr()) as i64
    }
}

unsafe extern "C" fn helper_newarray(ctx: *mut VmContext, count_val: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let count = count_val as usize;
    let mut argv = [0usize; 16];
    pop_args_to_buf(rt, count, &mut argv);
    rb_ary_new_from_values(count as c_long, argv.as_ptr()) as i64
}

unsafe extern "C" fn helper_newhash(ctx: *mut VmContext, count_val: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let count = count_val as usize;
    let mut argv = [0usize; 16];
    pop_args_to_buf(rt, count, &mut argv);
    let h = rb_hash_new_capa((count / 2) as c_long);
    for pair in argv[..count].chunks_exact(2) {
        rb_hash_aset(h, pair[0], pair[1]);
    }
    h as i64
}

unsafe extern "C" fn helper_opt_plus(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        let sum = (lhs >> 1).wrapping_add(rhs >> 1);
        let shl = (sum as u64) << 1;
        if ((shl as i64) >> 1) == sum {
            return (shl | 1) as i64;
        }
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[0], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_minus(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        let diff = (lhs >> 1).wrapping_sub(rhs >> 1);
        let shl = (diff as u64) << 1;
        if ((shl as i64) >> 1) == diff {
            return (shl | 1) as i64;
        }
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[1], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_mult(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        let ua = lhs >> 1;
        let ub = rhs >> 1;
        if let Some(prod) = ua.checked_mul(ub) {
            let shl = (prod as u64) << 1;
            if ((shl as i64) >> 1) == prod {
                return (shl | 1) as i64;
            }
        }
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[2], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_eq(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if ((lhs & rhs & 1) != 0)
        || (((lhs & 0xff) == 0x0c) && ((rhs & 0xff) == 0x0c))
        || matches!(lhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
        || matches!(rhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
    {
        return if lhs == rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    if is_heap_obj(lhs as VALUE) && is_heap_obj(rhs as VALUE) {
        let lk = (*(lhs as *const RBasic)).klass;
        let rk = (*(rhs as *const RBasic)).klass;
        if lk == rb_cString && rk == rb_cString && (rt.bop_flags() & BOP_STR_EQ) != 0 {
            return rb_str_equal(lhs as VALUE, rhs as VALUE) as i64;
        }
    }
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[3], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_neq(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if ((lhs & rhs & 1) != 0)
        || (((lhs & 0xff) == 0x0c) && ((rhs & 0xff) == 0x0c))
        || matches!(lhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
        || matches!(rhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
    {
        return if lhs != rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    if is_heap_obj(lhs as VALUE) && is_heap_obj(rhs as VALUE) {
        let lk = (*(lhs as *const RBasic)).klass;
        let rk = (*(rhs as *const RBasic)).klass;
        if lk == rb_cString && rk == rb_cString && (rt.bop_flags() & BOP_STR_EQ) != 0 {
            return if rb_str_equal(lhs as VALUE, rhs as VALUE) == RUBY_QTRUE as VALUE {
                RUBY_QFALSE
            } else {
                RUBY_QTRUE
            };
        }
    }
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[4], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_lt(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        return if lhs < rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[5], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_le(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        return if lhs <= rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[6], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_gt(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        return if lhs > rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[7], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_ge(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if (lhs & rhs & 1) != 0 {
        return if lhs >= rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[8], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_aref(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        let bops = rt.bop_flags();
        if klass == rb_cHash && (bops & BOP_HASH_AREF) != 0 {
            return rb_hash_aref(obj, key as VALUE) as i64;
        }
        if klass == rb_cArray && (key & 1) != 0 && (bops & BOP_ARY_AREF) != 0 {
            return rb_ary_entry(obj, (key >> 1) as c_long) as i64;
        }
    }
    let k = key as VALUE;
    rb_funcallv_public(obj, rt.id_aref, 1, &k) as i64
}

unsafe extern "C" fn helper_opt_aset(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let stk = &mut *rt.arg_stack.get();
    let val = stk.pop().unwrap_or(RUBY_QNIL as VALUE);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        if klass == rb_cHash && (rt.bop_flags() & BOP_HASH_ASET) != 0 {
            return rb_hash_aset(obj, key as VALUE, val) as i64;
        }
    }
    let argv = [key as VALUE, val];
    rb_funcallv_public(obj, rt.id_aset, 2, argv.as_ptr()) as i64
}

unsafe extern "C" fn helper_opt_not(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    let klass = recv_class(obj);
    if (rt.bop_flags() & BOP_CORE_NOT) != 0
        && (klass == rb_cNilClass
            || klass == rb_cTrueClass
            || klass == rb_cFalseClass
            || klass == rb_cInteger
            || klass == rb_cSymbol
            || klass == rb_cString
            || klass == rb_cArray
            || klass == rb_cHash)
    {
        return if (recv & !RUBY_QNIL) == 0 {
            RUBY_QTRUE
        } else {
            RUBY_QFALSE
        };
    }
    rb_funcallv_public(obj, rt.id_not, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_nil_p(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    let klass = recv_class(obj);
    if (rt.bop_flags() & BOP_CORE_NIL_P) != 0
        && (klass == rb_cNilClass
            || klass == rb_cTrueClass
            || klass == rb_cFalseClass
            || klass == rb_cInteger
            || klass == rb_cSymbol
            || klass == rb_cString
            || klass == rb_cArray
            || klass == rb_cHash)
    {
        return if recv == RUBY_QNIL {
            RUBY_QTRUE
        } else {
            RUBY_QFALSE
        };
    }
    rb_funcallv_public(obj, rt.id_nil_p, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_empty_p(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        let bops = rt.bop_flags();
        if klass == rb_cString && (bops & BOP_STR_EMPTY) != 0 {
            return if rstring_byte_len(obj) == 0 {
                RUBY_QTRUE
            } else {
                RUBY_QFALSE
            };
        }
        if klass == rb_cArray && (bops & BOP_ARY_EMPTY) != 0 {
            return if rarray_len(obj) == 0 {
                RUBY_QTRUE
            } else {
                RUBY_QFALSE
            };
        }
        if klass == rb_cHash && (bops & BOP_HASH_EMPTY) != 0 {
            return if rb_hash_size_num(obj) == 0 {
                RUBY_QTRUE
            } else {
                RUBY_QFALSE
            };
        }
    }
    rb_funcallv_public(obj, rt.id_empty_p, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_length(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        let bops = rt.bop_flags();
        if klass == rb_cArray && (bops & BOP_ARY_LENGTH) != 0 {
            return int2fix(rarray_len(obj) as i64);
        }
        if klass == rb_cHash && (bops & BOP_HASH_LENGTH) != 0 {
            return int2fix(rb_hash_size_num(obj) as i64);
        }
        if klass == rb_cString && (bops & BOP_STR_LENGTH) != 0 {
            return rb_str_length(obj) as i64;
        }
    }
    rb_funcallv_public(obj, rt.id_length, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_size(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        let bops = rt.bop_flags();
        if klass == rb_cArray && (bops & BOP_ARY_SIZE) != 0 {
            return int2fix(rarray_len(obj) as i64);
        }
        if klass == rb_cHash && (bops & BOP_HASH_SIZE) != 0 {
            return int2fix(rb_hash_size_num(obj) as i64);
        }
        if klass == rb_cString && (bops & BOP_STR_SIZE) != 0 {
            return rb_str_length(obj) as i64;
        }
    }
    rb_funcallv_public(obj, rt.id_size, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_succ(ctx: *mut VmContext, recv: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    if (recv & 1) != 0 && (rt.bop_flags() & BOP_INT_SUCC) != 0 {
        let sum = (recv >> 1).wrapping_add(1);
        let shl = (sum as u64) << 1;
        if ((shl as i64) >> 1) == sum {
            return (shl | 1) as i64;
        }
    }
    rb_funcallv_public(recv as VALUE, rt.id_succ, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_opt_ltlt(ctx: *mut VmContext, recv: i64, rhs: i64) -> i64 {
    let rt = rt_state(ctx);
    let obj = recv as VALUE;
    if is_heap_obj(obj) {
        let klass = (*(obj as *const RBasic)).klass;
        let bops = rt.bop_flags();
        if klass == rb_cArray && (bops & BOP_ARY_LTLT) != 0 {
            return rb_ary_push(obj, rhs as VALUE) as i64;
        }
        if klass == rb_cString && (bops & BOP_STR_LTLT) != 0 {
            return rb_str_concat(obj, rhs as VALUE) as i64;
        }
    }
    let r = rhs as VALUE;
    rb_funcallv_public(obj, rt.id_ltlt, 1, &r) as i64
}

unsafe extern "C" fn helper_defined_ivar(ctx: *mut VmContext, push_true: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let id = rt.slots[slot_id].ivars[idx].id;
    let obj = (*ctx).self_val as VALUE;
    if rb_ivar_defined(obj, id) == RUBY_QTRUE as VALUE {
        if push_true != 0 {
            RUBY_QTRUE
        } else {
            rt.str_ivar_defined as i64
        }
    } else {
        RUBY_QNIL
    }
}

unsafe extern "C" fn helper_objtostring(ctx: *mut VmContext, val: i64, _unused: i64) -> i64 {
    let obj = val as VALUE;
    if is_heap_obj(obj) && (*(obj as *const RBasic)).klass == rb_cString {
        return val;
    }
    let rt = rt_state(ctx);
    rb_funcallv(obj, rt.id_to_s, 0, core::ptr::null()) as i64
}

unsafe extern "C" fn helper_anytostring(_ctx: *mut VmContext, orig: i64, coerced: i64) -> i64 {
    let c = coerced as VALUE;
    if is_heap_obj(c) && ((*(c as *const RBasic)).flags & RUBY_T_MASK) == RUBY_T_STRING {
        return coerced;
    }
    rb_any_to_s(orig as VALUE) as i64
}

unsafe extern "C" fn helper_concatstrings(
    ctx: *mut VmContext,
    count_val: i64,
    _unused: i64,
) -> i64 {
    let rt = rt_state(ctx);
    let count = count_val as usize;
    let mut argv = [0usize; 16];
    pop_args_to_buf(rt, count, &mut argv);
    let mut total = 0isize;
    for &item in &argv[..count] {
        if is_heap_obj(item) && ((*(item as *const RBasic)).flags & RUBY_T_MASK) == RUBY_T_STRING {
            total += rstring_byte_len(item).max(0);
        }
    }
    let buf = rb_str_buf_new(total as c_long);
    for &item in &argv[..count] {
        rb_str_buf_append(buf, item);
    }
    buf as i64
}

unsafe extern "C" fn helper_duparray(ctx: *mut VmContext, key: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    rb_ary_dup(rt.slots[slot_id].literals[idx]) as i64
}

unsafe extern "C" fn helper_extra_arg(ctx: *mut VmContext, extra_idx: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    (*rt.extra_args.get())[extra_idx as usize] as i64
}

unsafe extern "C" fn helper_argc(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let rt = rt_state(ctx);
    *rt.call_argc.get() as i64
}

unsafe fn register_cruby_helpers(engine: &mut CodeKvEngine) {
    let helpers: [crate::dispatch::SlotFn; 35] = [
        helper_ivar_get,
        helper_ivar_set,
        helper_const_get,
        helper_literal,
        helper_putstring,
        helper_send0,
        helper_push_arg,
        helper_send_n,
        helper_newarray,
        helper_newhash,
        helper_opt_plus,
        helper_opt_minus,
        helper_opt_mult,
        helper_opt_eq,
        helper_opt_neq,
        helper_opt_lt,
        helper_opt_le,
        helper_opt_gt,
        helper_opt_ge,
        helper_opt_aref,
        helper_opt_aset,
        helper_opt_not,
        helper_opt_nil_p,
        helper_opt_empty_p,
        helper_opt_length,
        helper_opt_size,
        helper_opt_succ,
        helper_opt_ltlt,
        helper_defined_ivar,
        helper_objtostring,
        helper_anytostring,
        helper_concatstrings,
        helper_duparray,
        helper_extra_arg,
        helper_argc,
    ];
    for (idx, func) in helpers.into_iter().enumerate() {
        engine.register_helper(idx, func);
    }
}

unsafe fn read_owner_chain(rt: &CrubyRuntimeState, arr_val: VALUE) -> Vec<VALUE> {
    if arr_val == RUBY_QNIL as VALUE {
        return vec![rb_cObject];
    }
    let len_val = rb_funcallv(arr_val, rt.id_length, 0, core::ptr::null());
    let len = fix2int(len_val as i64).max(0) as usize;
    let mut out = Vec::with_capacity(len.max(1));
    for i in 0..len {
        let idx_val = int2fix(i as i64) as VALUE;
        let m = rb_funcallv(arr_val, rt.id_aref, 1, &idx_val);
        rb_gc_register_mark_object(m);
        out.push(m);
    }
    if out.is_empty() {
        out.push(rb_cObject);
    }
    out
}

unsafe fn populate_slot_table(
    rt: &mut CrubyRuntimeState,
    slot_id: SlotId,
    owner_chain: Vec<VALUE>,
    iseq: &YarvIseq,
) {
    let idx = slot_id as usize;
    if idx >= rt.slots.len() {
        return;
    }
    let mut tbl = SlotRuntimeTable::default();
    let intern_bytes = |bytes: &[u8]| rb_intern2(bytes.as_ptr().cast(), bytes.len() as isize);

    for op in &iseq.ops {
        match op {
            YarvOp::GetIvar(name) | YarvOp::SetIvar(name) | YarvOp::DefinedIvar { name, .. } => {
                tbl.ivars.push(IvarEntry::new(intern_bytes(name)));
            }
            YarvOp::PutSym(name) => {
                let sym = rb_id2sym(intern_bytes(name));
                rb_gc_register_mark_object(sym);
                tbl.literals.push(sym);
            }
            YarvOp::PutFloat(bits) => {
                let flt = rb_float_new(f64::from_bits(*bits));
                rb_gc_register_mark_object(flt);
                tbl.literals.push(flt);
            }
            YarvOp::PutStrFrozen(bytes) => {
                let raw = rb_str_new(bytes.as_ptr().cast(), bytes.len() as c_long);
                let frozen = rb_str_new_frozen(raw);
                rb_gc_register_mark_object(frozen);
                tbl.literals.push(frozen);
            }
            YarvOp::PutStrMut(bytes) => {
                let raw = rb_str_new(bytes.as_ptr().cast(), bytes.len() as c_long);
                rb_gc_register_mark_object(raw);
                tbl.literals.push(raw);
            }
            YarvOp::DupArray(elems) => {
                let mut vals = Vec::with_capacity(elems.len());
                for elem in elems {
                    let v = match elem {
                        ArrayLitItem::Fix(n) => int2fix(*n) as VALUE,
                        ArrayLitItem::Bool(b) => {
                            if *b {
                                RUBY_QTRUE as VALUE
                            } else {
                                RUBY_QFALSE as VALUE
                            }
                        }
                        ArrayLitItem::Nil => RUBY_QNIL as VALUE,
                        ArrayLitItem::Sym(s) => rb_id2sym(intern_bytes(s)),
                        ArrayLitItem::StrFrozen(s) => {
                            let r = rb_str_new(s.as_ptr().cast(), s.len() as c_long);
                            rb_str_new_frozen(r)
                        }
                        ArrayLitItem::StrMut(s) => rb_str_new(s.as_ptr().cast(), s.len() as c_long),
                        ArrayLitItem::FloatBits(bits) => rb_float_new(f64::from_bits(*bits)),
                    };
                    vals.push(v);
                }
                let ary = rb_ary_new_from_values(vals.len() as c_long, vals.as_ptr());
                rb_gc_register_mark_object(ary);
                tbl.literals.push(ary);
            }
            YarvOp::GetConstPath {
                is_absolute,
                segments,
            } => {
                let ids = segments.iter().map(|s| intern_bytes(s)).collect();
                tbl.const_paths.push(ConstPathEntry {
                    is_absolute: *is_absolute,
                    owner_chain: owner_chain.clone(),
                    ids,
                    cached_epoch: UnsafeCell::new(0),
                    cached_val: UnsafeCell::new(0),
                });
            }
            YarvOp::SendRt {
                argc,
                is_fcall,
                mid,
            } => {
                tbl.sends
                    .push(SendEntry::new(intern_bytes(mid), *argc, *is_fcall));
            }
            _ => {}
        }
    }

    rt.slots[idx] = tbl;
}

unsafe fn ruby_str(mut v: VALUE) -> String {
    let ptr = rb_string_value_cstr(&mut v as *mut VALUE);
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().into_owned()
}

fn decode_quality(q: i64) -> CoatQuality {
    match q {
        0 => CoatQuality::Dry,
        1 => CoatQuality::Primer,
        2 => CoatQuality::Polished,
        _ => CoatQuality::Sealed,
    }
}

unsafe extern "C" fn cruby_open(
    _mod: VALUE,
    path_val: VALUE,
    max_slots_val: VALUE,
    arena_cap_val: VALUE,
) -> VALUE {
    let path = ruby_str(path_val);
    let max_slots = fix2int(max_slots_val as i64).max(1) as usize;
    let arena_cap = fix2int(arena_cap_val as i64).max(16384) as usize;

    let mut engine = match CodeKvEngine::open(path, max_slots, arena_cap) {
        Ok(e) => Box::new(e),
        Err(_) => return RUBY_QNIL as VALUE,
    };
    register_cruby_helpers(&mut engine);
    let runtime = Box::new(CrubyRuntimeState::new(max_slots));

    let mut reg = registry().lock().unwrap();
    let handle = reg.next_handle;
    reg.next_handle = reg.next_handle.wrapping_add(1).max(1);
    reg.engines.insert(handle, EngineHolder { engine, runtime });
    int2fix(handle as i64) as VALUE
}

unsafe extern "C" fn cruby_close(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    METHOD_EPOCH.fetch_add(1, Ordering::AcqRel);
    CONST_EPOCH.fetch_add(1, Ordering::AcqRel);
    for entry in &DIRECT_SLOTS {
        if entry.handle.load(Ordering::Acquire) == handle {
            entry
                .dispatch_ptr
                .store(core::ptr::null_mut(), Ordering::Release);
            entry.klass_val.store(0, Ordering::Release);
            entry.pub_mid.store(0, Ordering::Release);
            entry.handle.store(0, Ordering::Release);
        }
    }
    let mut reg = registry().lock().unwrap();
    reg.engines.remove(&handle);
    RUBY_QTRUE as VALUE
}

unsafe extern "C" fn cruby_quality(_mod: VALUE, handle_val: VALUE, slot_id_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let reg = registry().lock().unwrap();
    let q = reg
        .engines
        .get(&handle)
        .map(|h| h.engine.quality(slot_id) as i64)
        .unwrap_or(0);
    int2fix(q) as VALUE
}

unsafe extern "C" fn cruby_matches_active_key(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    ns_val: VALUE,
    yarv_val: VALUE,
    epoch_val: VALUE,
    owner_chain_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let ns = ruby_str(ns_val);
    let yarv = ruby_str(yarv_val);
    let epoch = fix2int(epoch_val as i64) as u64;
    let expected = SlotKey::from_parts(&ns, yarv.as_bytes(), epoch);

    let (matched, owner_chain_opt) = {
        let reg = registry().lock().unwrap();
        let matched = reg
            .engines
            .get(&handle)
            .and_then(|h| h.engine.active_key(slot_id))
            .is_some_and(|k| k == expected);
        if !matched {
            (false, None)
        } else {
            let chain = reg
                .engines
                .get(&handle)
                .map(|h| read_owner_chain(&h.runtime, owner_chain_val));
            (true, chain)
        }
    };

    if matched {
        if let (Some(owner_chain), Ok(iseq)) = (owner_chain_opt, parse_yarv_text(&yarv)) {
            let mut reg = registry().lock().unwrap();
            if let Some(holder) = reg.engines.get_mut(&handle) {
                populate_slot_table(&mut holder.runtime, slot_id, owner_chain, &iseq);
            }
        }
    }

    (if matched { RUBY_QTRUE } else { RUBY_QFALSE }) as VALUE
}

unsafe extern "C" fn cruby_paint_yarv(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    ns_val: VALUE,
    yarv_val: VALUE,
    epoch_val: VALUE,
    quality_val: VALUE,
    owner_chain_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let ns = ruby_str(ns_val);
    let yarv = ruby_str(yarv_val);
    let epoch = fix2int(epoch_val as i64) as u64;
    let quality = decode_quality(fix2int(quality_val as i64));

    let iseq = match parse_yarv_text(&yarv) {
        Ok(i) => i,
        Err(YarvError::UnsupportedOpcode(_)) | Err(YarvError::UnsupportedArity(_)) => {
            return int2fix(0) as VALUE
        }
        Err(_) => return int2fix(-1) as VALUE,
    };
    let ir = match compile_yarv_for_slot(&iseq, Some(mri_runtime()), slot_id) {
        Ok(ir) => ir,
        Err(YarvError::UnsupportedArity(_))
        | Err(YarvError::UnsupportedOpcode(_))
        | Err(YarvError::Ir(IrError::TooManyFrameSlots)) => return int2fix(0) as VALUE,
        Err(_) => return int2fix(-1) as VALUE,
    };

    let owner_chain = {
        let reg = registry().lock().unwrap();
        let Some(holder) = reg.engines.get(&handle) else {
            return int2fix(-1) as VALUE;
        };
        read_owner_chain(&holder.runtime, owner_chain_val)
    };

    let key = SlotKey::from_parts(&ns, yarv.as_bytes(), epoch);
    let mut reg = registry().lock().unwrap();
    let Some(holder) = reg.engines.get_mut(&handle) else {
        return int2fix(-1) as VALUE;
    };
    populate_slot_table(&mut holder.runtime, slot_id, owner_chain, &iseq);

    match holder.engine.paint_tiered(slot_id, key, quality, &ir) {
        Ok(PaintOutcome::Painted(_)) => int2fix(1) as VALUE,
        Ok(PaintOutcome::SkippedAlreadySealed) => int2fix(2) as VALUE,
        Ok(PaintOutcome::SkippedNotHigherQuality) => int2fix(3) as VALUE,
        Err(_) => int2fix(-1) as VALUE,
    }
}

unsafe extern "C" fn cruby_invalidate(_mod: VALUE, handle_val: VALUE, slot_id_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    METHOD_EPOCH.fetch_add(1, Ordering::AcqRel);
    CONST_EPOCH.fetch_add(1, Ordering::AcqRel);
    let mut reg = registry().lock().unwrap();
    let Some(holder) = reg.engines.get_mut(&handle) else {
        return int2fix(0) as VALUE;
    };
    let targets = &mut *holder.runtime.direct_targets.get();
    for entry in &DIRECT_SLOTS {
        if entry.handle.load(Ordering::Acquire) == handle
            && entry.slot_id.load(Ordering::Acquire) == slot_id
        {
            let k = entry.klass_val.load(Ordering::Relaxed);
            let m = entry.pub_mid.load(Ordering::Relaxed);
            if k != 0 && m != 0 {
                targets.remove(&(k, m));
            }
        }
    }
    match holder.engine.invalidate(slot_id) {
        Ok(list) => int2fix(list.len() as i64) as VALUE,
        Err(_) => int2fix(-1) as VALUE,
    }
}

unsafe extern "C" fn cruby_bump_method_epoch(_mod: VALUE) -> VALUE {
    METHOD_EPOCH.fetch_add(1, Ordering::AcqRel);
    RUBY_QTRUE as VALUE
}

unsafe extern "C" fn cruby_bump_const_epoch(_mod: VALUE) -> VALUE {
    CONST_EPOCH.fetch_add(1, Ordering::AcqRel);
    RUBY_QTRUE as VALUE
}

unsafe extern "C" fn cruby_intern_id(_mod: VALUE, sym_str_val: VALUE) -> VALUE {
    let name = ruby_str(sym_str_val);
    let id = rb_intern2(name.as_ptr().cast(), name.len() as isize);
    let mut reg = registry().lock().unwrap();
    let idx = reg.ids.len();
    reg.ids.push(id);
    int2fix(idx as i64) as VALUE
}

unsafe extern "C" fn cruby_install_direct(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    klass_val: VALUE,
    mid_str_val: VALUE,
    orig_str_val: VALUE,
    arity_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let mid_name = ruby_str(mid_str_val);
    let orig_name = ruby_str(orig_str_val);
    let raw_arity = fix2int(arity_val as i64);
    let (min_arity, max_arity) = if raw_arity < 0 {
        return RUBY_QFALSE as VALUE;
    } else if (raw_arity >> 8) == 0 {
        (raw_arity, raw_arity)
    } else {
        (raw_arity & 0xFF, (raw_arity >> 8) & 0xFF)
    };
    if !(0..=6).contains(&max_arity) || min_arity > max_arity {
        return RUBY_QFALSE as VALUE;
    }

    let (dispatch_ptr, dispatch_base, rt_helpers, runtime_data) = {
        let reg = registry().lock().unwrap();
        let Some(holder) = reg.engines.get(&handle) else {
            return RUBY_QFALSE as VALUE;
        };
        (
            holder.engine.dispatch_slot_ptr(slot_id) as *mut AtomicUsize,
            holder.engine.dispatch_base_ptr() as *mut AtomicUsize,
            holder.engine.rt_helpers_ptr() as *mut usize,
            (&*holder.runtime as *const CrubyRuntimeState) as *mut c_void,
        )
    };

    let orig_mid = rb_intern2(orig_name.as_ptr().cast(), orig_name.len() as isize);
    let pub_mid = rb_intern2(mid_name.as_ptr().cast(), mid_name.len() as isize);

    let mut chosen: Option<usize> = None;
    for (idx, entry) in DIRECT_SLOTS.iter().enumerate() {
        if entry.handle.load(Ordering::Acquire) == handle
            && entry.slot_id.load(Ordering::Acquire) == slot_id
        {
            chosen = Some(idx);
            break;
        }
    }
    if chosen.is_none() {
        for (idx, entry) in DIRECT_SLOTS.iter().enumerate() {
            if entry
                .handle
                .compare_exchange(0, handle, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                entry.slot_id.store(slot_id, Ordering::Release);
                chosen = Some(idx);
                break;
            }
        }
    }

    let Some(idx) = chosen else {
        return RUBY_QFALSE as VALUE;
    };

    let entry = &DIRECT_SLOTS[idx];
    entry.dispatch_base.store(dispatch_base, Ordering::Relaxed);
    entry.rt_helpers.store(rt_helpers, Ordering::Relaxed);
    entry.runtime_data.store(runtime_data, Ordering::Relaxed);
    entry.klass_val.store(klass_val, Ordering::Relaxed);
    entry.pub_mid.store(pub_mid, Ordering::Relaxed);
    entry.orig_mid.store(orig_mid, Ordering::Relaxed);
    entry.min_argc.store(min_arity as u8, Ordering::Relaxed);
    entry
        .expected_argc
        .store(max_arity as u8, Ordering::Relaxed);
    entry.dispatch_ptr.store(dispatch_ptr, Ordering::Release);

    {
        let reg = registry().lock().unwrap();
        if let Some(holder) = reg.engines.get(&handle) {
            (*holder.runtime.direct_targets.get()).insert(
                (klass_val, pub_mid),
                DirectTarget {
                    dispatch_ptr,
                    min_argc: min_arity as u8,
                    expected_argc: max_arity as u8,
                },
            );
        }
    }
    METHOD_EPOCH.fetch_add(1, Ordering::AcqRel);

    let mut c_name = Vec::with_capacity(mid_name.len() + 1);
    c_name.extend_from_slice(mid_name.as_bytes());
    c_name.push(0);
    let (tramp_kind, rb_argc) = if min_arity == max_arity && min_arity <= 2 {
        (min_arity as u8, min_arity as c_int)
    } else {
        (3u8, -1 as c_int)
    };
    rb_define_method(
        klass_val,
        c_name.as_ptr().cast(),
        direct_trampoline_ptr(tramp_kind, idx),
        rb_argc,
    );

    RUBY_QTRUE as VALUE
}

unsafe extern "C" fn cruby_invoke(
    _mod: VALUE,
    packed_val: VALUE,
    recv: VALUE,
    id_idx_val: VALUE,
    a_val: VALUE,
    b_val: VALUE,
) -> VALUE {
    let packed = fix2int(packed_val as i64) as u64;
    let argc = (packed & 0xF) as c_int;
    let slot_id = ((packed >> 4) & 0xFFFF_FFFF) as SlotId;
    let handle = (packed >> 36) as u32;
    let id_idx = fix2int(id_idx_val as i64) as usize;

    let (res, mid) = {
        let reg = registry().lock().unwrap();
        let mid = reg.ids.get(id_idx).copied().unwrap_or(0);
        let res = if let Some(holder) = reg.engines.get(&handle) {
            let rt_ptr = (&*holder.runtime as *const CrubyRuntimeState) as *mut c_void;
            let (out, _hits) = holder.engine.call_with_context(
                slot_id,
                recv as i64,
                rt_ptr,
                a_val as i64,
                b_val as i64,
                RUBY_QUNDEF,
            );
            out
        } else {
            RUBY_QUNDEF
        };
        (res, mid)
    };

    if res != RUBY_QUNDEF {
        return res as VALUE;
    }

    // Mutex guard is dropped before calling rb_funcallv so recursive/deopted Ruby calls never deadlock.
    let argv = [a_val, b_val];
    rb_funcallv(recv, mid, argc, argv.as_ptr())
}

unsafe extern "C" fn cruby_compact(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let mut reg = registry().lock().unwrap();
    let Some(holder) = reg.engines.get_mut(&handle) else {
        return int2fix(-1) as VALUE;
    };
    match holder.engine.compact() {
        Ok(stats) => int2fix(stats.reclaimed_buckets as i64) as VALUE,
        Err(_) => int2fix(-1) as VALUE,
    }
}

unsafe extern "C" fn cruby_slab_bytes(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let reg = registry().lock().unwrap();
    let bytes = reg
        .engines
        .get(&handle)
        .and_then(|h| h.engine.slab_file_len().ok())
        .unwrap_or(0);
    int2fix(bytes as i64) as VALUE
}

unsafe extern "C" fn cruby_arena_bytes(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let reg = registry().lock().unwrap();
    let bytes = reg
        .engines
        .get(&handle)
        .map(|h| h.engine.arena_used())
        .unwrap_or(0);
    int2fix(bytes as i64) as VALUE
}

unsafe extern "C" fn cruby_actor_open(
    _mod: VALUE,
    path_val: VALUE,
    max_slots_val: VALUE,
    arena_cap_val: VALUE,
    workers_val: VALUE,
    reductions_val: VALUE,
) -> VALUE {
    let path = ruby_str(path_val);
    let max_slots = fix2int(max_slots_val as i64).max(1) as usize;
    let arena_cap = fix2int(arena_cap_val as i64).max(16384) as usize;
    let workers = fix2int(workers_val as i64).max(1) as usize;
    let reductions = fix2int(reductions_val as i64).max(1) as u64;

    let Ok(sys) = ActorSystem::open(path, max_slots, arena_cap, workers, reductions) else {
        return RUBY_QNIL as VALUE;
    };

    let mut reg = registry().lock().unwrap();
    let handle = reg.next_handle;
    reg.next_handle = reg.next_handle.wrapping_add(1).max(1);
    reg.actor_systems.insert(handle, sys);
    int2fix(handle as i64) as VALUE
}

unsafe extern "C" fn cruby_actor_close(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let removed = {
        let mut reg = registry().lock().unwrap();
        reg.actor_systems.remove(&handle)
    };
    drop(removed);
    RUBY_QTRUE as VALUE
}

fn is_pure_actor_yarv(iseq: &YarvIseq) -> bool {
    iseq.lead_num <= 2
        && iseq.opt_labels.is_empty()
        && iseq.ops.iter().all(|op| {
            !matches!(
                op,
                YarvOp::GetIvar(_)
                    | YarvOp::SetIvar(_)
                    | YarvOp::DefinedIvar { .. }
                    | YarvOp::GetConstPath { .. }
                    | YarvOp::SendRt { .. }
                    | YarvOp::SendSelfSlot { .. }
                    | YarvOp::OptAref
                    | YarvOp::OptAset
                    | YarvOp::OptNot
                    | YarvOp::OptNilP
                    | YarvOp::OptEmptyP
                    | YarvOp::OptLength
                    | YarvOp::OptSize
                    | YarvOp::OptSucc
                    | YarvOp::OptLtLt
                    | YarvOp::NewArray(_)
                    | YarvOp::NewHash(_)
                    | YarvOp::ObjToString
                    | YarvOp::AnyToString
                    | YarvOp::ConcatStrings(_)
                    | YarvOp::DupArray(_)
                    | YarvOp::PutSym(_)
                    | YarvOp::PutFloat(_)
                    | YarvOp::PutStrFrozen(_)
                    | YarvOp::PutStrMut(_)
                    | YarvOp::DupN(_)
                    | YarvOp::BranchNil(_)
            )
        })
}

unsafe extern "C" fn cruby_actor_paint_yarv(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    ns_val: VALUE,
    yarv_val: VALUE,
    epoch_val: VALUE,
    quality_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let ns = ruby_str(ns_val);
    let yarv = ruby_str(yarv_val);
    let epoch = fix2int(epoch_val as i64) as u64;
    let quality = decode_quality(fix2int(quality_val as i64));

    let iseq = match parse_yarv_text(&yarv) {
        Ok(i) => i,
        Err(YarvError::UnsupportedOpcode(_)) | Err(YarvError::UnsupportedArity(_)) => {
            return int2fix(0) as VALUE
        }
        Err(_) => return int2fix(-1) as VALUE,
    };
    if !is_pure_actor_yarv(&iseq) {
        return int2fix(0) as VALUE;
    }

    let sys = {
        let reg = registry().lock().unwrap();
        let Some(s) = reg.actor_systems.get(&handle).cloned() else {
            return int2fix(-1) as VALUE;
        };
        s
    };

    match sys.paint_yarv_actor(slot_id, &ns, &yarv, epoch, quality) {
        Ok(PaintOutcome::Painted(_)) => int2fix(1) as VALUE,
        Ok(PaintOutcome::SkippedAlreadySealed) => int2fix(2) as VALUE,
        Ok(PaintOutcome::SkippedNotHigherQuality) => int2fix(3) as VALUE,
        Err(_) => int2fix(-1) as VALUE,
    }
}

unsafe extern "C" fn cruby_actor_matches_key(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    ns_val: VALUE,
    yarv_val: VALUE,
    epoch_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let ns = ruby_str(ns_val);
    let yarv = ruby_str(yarv_val);
    let epoch = fix2int(epoch_val as i64) as u64;
    let key = SlotKey::from_parts(&ns, yarv.as_bytes(), epoch);

    let sys = {
        let reg = registry().lock().unwrap();
        reg.actor_systems.get(&handle).cloned()
    };
    let matched = sys.is_some_and(|s| s.matches_active_key(slot_id, key));
    (if matched { RUBY_QTRUE } else { RUBY_QFALSE }) as VALUE
}

unsafe extern "C" fn cruby_actor_spawn(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    init_state_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let sys = {
        let reg = registry().lock().unwrap();
        let Some(s) = reg.actor_systems.get(&handle).cloned() else {
            return RUBY_QNIL as VALUE;
        };
        s
    };
    let pid = sys.spawn(slot_id, init_state_val as i64);
    int2fix(pid.0 as i64) as VALUE
}

unsafe extern "C" fn cruby_actor_spawn_supervised(
    _mod: VALUE,
    handle_val: VALUE,
    slot_id_val: VALUE,
    init_state_val: VALUE,
    max_restarts_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let max_restarts = fix2int(max_restarts_val as i64).max(0) as u32;
    let sys = {
        let reg = registry().lock().unwrap();
        let Some(s) = reg.actor_systems.get(&handle).cloned() else {
            return RUBY_QNIL as VALUE;
        };
        s
    };
    let pid = sys.spawn_supervised(slot_id, init_state_val as i64, max_restarts);
    int2fix(pid.0 as i64) as VALUE
}

unsafe extern "C" fn cruby_actor_send(
    _mod: VALUE,
    handle_val: VALUE,
    from_pid_val: VALUE,
    to_pid_val: VALUE,
    msg_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let from = ActorId(fix2int(from_pid_val as i64).max(0) as u64);
    let to = ActorId(fix2int(to_pid_val as i64).max(0) as u64);
    let sys = {
        let reg = registry().lock().unwrap();
        reg.actor_systems.get(&handle).cloned()
    };
    let ok = sys.is_some_and(|s| s.send(from, to, msg_val as i64));
    (if ok { RUBY_QTRUE } else { RUBY_QFALSE }) as VALUE
}

unsafe extern "C" fn cruby_actor_state(_mod: VALUE, handle_val: VALUE, pid_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let pid = ActorId(fix2int(pid_val as i64).max(0) as u64);
    let sys = {
        let reg = registry().lock().unwrap();
        reg.actor_systems.get(&handle).cloned()
    };
    match sys.and_then(|s| s.actor_state(pid)) {
        Some(v) => v as VALUE,
        None => RUBY_QNIL as VALUE,
    }
}

unsafe extern "C" fn cruby_actor_wait_idle(
    _mod: VALUE,
    handle_val: VALUE,
    timeout_ms_val: VALUE,
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let ms = fix2int(timeout_ms_val as i64).max(0) as u64;
    let sys = {
        let reg = registry().lock().unwrap();
        reg.actor_systems.get(&handle).cloned()
    };
    let ok = sys.is_some_and(|s| s.wait_idle(Duration::from_millis(ms)));
    (if ok { RUBY_QTRUE } else { RUBY_QFALSE }) as VALUE
}

unsafe extern "C" fn cruby_actor_metrics(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let sys = {
        let reg = registry().lock().unwrap();
        reg.actor_systems.get(&handle).cloned()
    };
    let Some(m) = sys.map(|s| s.metrics()) else {
        return RUBY_QNIL as VALUE;
    };
    let vals = [
        int2fix(m.spawned as i64) as VALUE,
        int2fix(m.messages_sent as i64) as VALUE,
        int2fix(m.messages_processed as i64) as VALUE,
        int2fix(m.preemptions as i64) as VALUE,
        int2fix(m.crashes as i64) as VALUE,
        int2fix(m.supervisor_restarts as i64) as VALUE,
    ];
    rb_ary_new_from_values(6, vals.as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn Init_red_cruby() {
    let m = rb_define_module(c"RedCompilerNative".as_ptr());
    rb_define_module_function(m, c"open".as_ptr(), cruby_open as *const c_void, 3);
    rb_define_module_function(m, c"close".as_ptr(), cruby_close as *const c_void, 1);
    rb_define_module_function(m, c"quality".as_ptr(), cruby_quality as *const c_void, 2);
    rb_define_module_function(
        m,
        c"matches_active_key".as_ptr(),
        cruby_matches_active_key as *const c_void,
        6,
    );
    rb_define_module_function(
        m,
        c"paint_yarv".as_ptr(),
        cruby_paint_yarv as *const c_void,
        7,
    );
    rb_define_module_function(
        m,
        c"invalidate".as_ptr(),
        cruby_invalidate as *const c_void,
        2,
    );
    rb_define_module_function(
        m,
        c"bump_method_epoch".as_ptr(),
        cruby_bump_method_epoch as *const c_void,
        0,
    );
    rb_define_module_function(
        m,
        c"bump_const_epoch".as_ptr(),
        cruby_bump_const_epoch as *const c_void,
        0,
    );
    rb_define_module_function(
        m,
        c"intern_id".as_ptr(),
        cruby_intern_id as *const c_void,
        1,
    );
    rb_define_module_function(
        m,
        c"install_direct".as_ptr(),
        cruby_install_direct as *const c_void,
        6,
    );
    rb_define_module_function(m, c"invoke".as_ptr(), cruby_invoke as *const c_void, 5);
    rb_define_module_function(m, c"compact".as_ptr(), cruby_compact as *const c_void, 1);
    rb_define_module_function(
        m,
        c"slab_bytes".as_ptr(),
        cruby_slab_bytes as *const c_void,
        1,
    );
    rb_define_module_function(
        m,
        c"arena_bytes".as_ptr(),
        cruby_arena_bytes as *const c_void,
        1,
    );
    rb_define_module_function(
        m,
        c"actor_open".as_ptr(),
        cruby_actor_open as *const c_void,
        5,
    );
    rb_define_module_function(
        m,
        c"actor_close".as_ptr(),
        cruby_actor_close as *const c_void,
        1,
    );
    rb_define_module_function(
        m,
        c"actor_paint_yarv".as_ptr(),
        cruby_actor_paint_yarv as *const c_void,
        6,
    );
    rb_define_module_function(
        m,
        c"actor_matches_key".as_ptr(),
        cruby_actor_matches_key as *const c_void,
        5,
    );
    rb_define_module_function(
        m,
        c"actor_spawn".as_ptr(),
        cruby_actor_spawn as *const c_void,
        3,
    );
    rb_define_module_function(
        m,
        c"actor_spawn_supervised".as_ptr(),
        cruby_actor_spawn_supervised as *const c_void,
        4,
    );
    rb_define_module_function(
        m,
        c"actor_send".as_ptr(),
        cruby_actor_send as *const c_void,
        4,
    );
    rb_define_module_function(
        m,
        c"actor_state".as_ptr(),
        cruby_actor_state as *const c_void,
        2,
    );
    rb_define_module_function(
        m,
        c"actor_wait_idle".as_ptr(),
        cruby_actor_wait_idle as *const c_void,
        2,
    );
    rb_define_module_function(
        m,
        c"actor_metrics".as_ptr(),
        cruby_actor_metrics as *const c_void,
        1,
    );
}
