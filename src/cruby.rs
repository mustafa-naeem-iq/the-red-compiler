use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_long, c_void, CStr};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, AtomicUsize, Ordering};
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
    compile_yarv_for_slot, fix2int, int2fix, parse_yarv_text, YarvError, YarvIseq, YarvOp,
    RUBY_QFALSE, RUBY_QNIL, RUBY_QTRUE, RUBY_QUNDEF,
};

pub type VALUE = usize;
pub type ID = usize;

type DirectFn = unsafe extern "C" fn(argc: c_int, argv: *const VALUE, recv: VALUE) -> VALUE;

extern "C" {
    static rb_cObject: VALUE;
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
    fn rb_const_defined_at(klass: VALUE, id: ID) -> c_int;
    fn rb_const_get_at(klass: VALUE, id: ID) -> VALUE;
    fn rb_const_get(klass: VALUE, id: ID) -> VALUE;
    fn rb_gc_register_mark_object(object: VALUE);
    fn rb_id2sym(id: ID) -> VALUE;
    fn rb_str_new(ptr: *const c_char, len: c_long) -> VALUE;
    fn rb_str_new_frozen(orig: VALUE) -> VALUE;
    fn rb_str_dup(str_val: VALUE) -> VALUE;
    fn rb_ary_new_from_values(n: c_long, elts: *const VALUE) -> VALUE;
    fn rb_hash_new() -> VALUE;
    fn rb_hash_aset(hash: VALUE, key: VALUE, val: VALUE) -> VALUE;
}

#[derive(Clone, Default)]
struct ConstPathEntry {
    is_absolute: bool,
    owner_chain: Vec<VALUE>,
    ids: Vec<ID>,
}

#[derive(Clone, Default)]
struct SendEntry {
    mid: ID,
    argc: u8,
    is_fcall: bool,
}

#[derive(Clone, Default)]
struct SlotRuntimeTable {
    ids: Vec<ID>,
    literals: Vec<VALUE>,
    const_paths: Vec<ConstPathEntry>,
    sends: Vec<SendEntry>,
}

pub struct CrubyRuntimeState {
    slots: Vec<SlotRuntimeTable>,
    arg_stack: UnsafeCell<Vec<VALUE>>,
    op_ids: [ID; 9],
    id_length: ID,
    id_aref: ID,
}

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
        Self {
            slots: vec![SlotRuntimeTable::default(); max_slots],
            arg_stack: UnsafeCell::new(Vec::with_capacity(64)),
            op_ids,
            id_length: intern("length"),
            id_aref: intern("[]"),
        }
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

const MAX_DIRECT_SLOTS: usize = 512;

struct DirectSlotEntry {
    handle: AtomicU32,
    slot_id: AtomicU32,
    dispatch_ptr: AtomicPtr<AtomicUsize>,
    dispatch_base: AtomicPtr<AtomicUsize>,
    rt_helpers: AtomicPtr<usize>,
    runtime_data: AtomicPtr<c_void>,
    orig_mid: AtomicUsize,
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
            orig_mid: AtomicUsize::new(0),
            expected_argc: AtomicU8::new(0),
        }
    }
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY_DIRECT_SLOT: DirectSlotEntry = DirectSlotEntry::empty();
static DIRECT_SLOTS: [DirectSlotEntry; MAX_DIRECT_SLOTS] = [EMPTY_DIRECT_SLOT; MAX_DIRECT_SLOTS];

unsafe extern "C" fn direct_entry<const IDX: usize>(
    argc: c_int,
    argv: *const VALUE,
    recv: VALUE,
) -> VALUE {
    let entry = &DIRECT_SLOTS[IDX];
    let slot_ptr = entry.dispatch_ptr.load(Ordering::Acquire);
    let orig_mid = entry.orig_mid.load(Ordering::Relaxed);
    let expected = entry.expected_argc.load(Ordering::Relaxed) as c_int;

    if slot_ptr.is_null() || argc != expected {
        return rb_funcallv(recv, orig_mid, argc, argv);
    }

    let fn_addr = (*slot_ptr).load(Ordering::Acquire);
    let a = if argc >= 1 { *argv } else { RUBY_QNIL as VALUE };
    let b = if argc >= 2 {
        *argv.add(1)
    } else {
        RUBY_QNIL as VALUE
    };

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

    rb_funcallv(recv, orig_mid, argc, argv)
}

macro_rules! direct_fn_table_64 {
    ($base:expr) => {
        [
            direct_entry::<{ $base + 0 }>,
            direct_entry::<{ $base + 1 }>,
            direct_entry::<{ $base + 2 }>,
            direct_entry::<{ $base + 3 }>,
            direct_entry::<{ $base + 4 }>,
            direct_entry::<{ $base + 5 }>,
            direct_entry::<{ $base + 6 }>,
            direct_entry::<{ $base + 7 }>,
            direct_entry::<{ $base + 8 }>,
            direct_entry::<{ $base + 9 }>,
            direct_entry::<{ $base + 10 }>,
            direct_entry::<{ $base + 11 }>,
            direct_entry::<{ $base + 12 }>,
            direct_entry::<{ $base + 13 }>,
            direct_entry::<{ $base + 14 }>,
            direct_entry::<{ $base + 15 }>,
            direct_entry::<{ $base + 16 }>,
            direct_entry::<{ $base + 17 }>,
            direct_entry::<{ $base + 18 }>,
            direct_entry::<{ $base + 19 }>,
            direct_entry::<{ $base + 20 }>,
            direct_entry::<{ $base + 21 }>,
            direct_entry::<{ $base + 22 }>,
            direct_entry::<{ $base + 23 }>,
            direct_entry::<{ $base + 24 }>,
            direct_entry::<{ $base + 25 }>,
            direct_entry::<{ $base + 26 }>,
            direct_entry::<{ $base + 27 }>,
            direct_entry::<{ $base + 28 }>,
            direct_entry::<{ $base + 29 }>,
            direct_entry::<{ $base + 30 }>,
            direct_entry::<{ $base + 31 }>,
            direct_entry::<{ $base + 32 }>,
            direct_entry::<{ $base + 33 }>,
            direct_entry::<{ $base + 34 }>,
            direct_entry::<{ $base + 35 }>,
            direct_entry::<{ $base + 36 }>,
            direct_entry::<{ $base + 37 }>,
            direct_entry::<{ $base + 38 }>,
            direct_entry::<{ $base + 39 }>,
            direct_entry::<{ $base + 40 }>,
            direct_entry::<{ $base + 41 }>,
            direct_entry::<{ $base + 42 }>,
            direct_entry::<{ $base + 43 }>,
            direct_entry::<{ $base + 44 }>,
            direct_entry::<{ $base + 45 }>,
            direct_entry::<{ $base + 46 }>,
            direct_entry::<{ $base + 47 }>,
            direct_entry::<{ $base + 48 }>,
            direct_entry::<{ $base + 49 }>,
            direct_entry::<{ $base + 50 }>,
            direct_entry::<{ $base + 51 }>,
            direct_entry::<{ $base + 52 }>,
            direct_entry::<{ $base + 53 }>,
            direct_entry::<{ $base + 54 }>,
            direct_entry::<{ $base + 55 }>,
            direct_entry::<{ $base + 56 }>,
            direct_entry::<{ $base + 57 }>,
            direct_entry::<{ $base + 58 }>,
            direct_entry::<{ $base + 59 }>,
            direct_entry::<{ $base + 60 }>,
            direct_entry::<{ $base + 61 }>,
            direct_entry::<{ $base + 62 }>,
            direct_entry::<{ $base + 63 }>,
        ]
    };
}

static DIRECT_TRAMPOLINES_0: [DirectFn; 64] = direct_fn_table_64!(0);
static DIRECT_TRAMPOLINES_1: [DirectFn; 64] = direct_fn_table_64!(64);
static DIRECT_TRAMPOLINES_2: [DirectFn; 64] = direct_fn_table_64!(128);
static DIRECT_TRAMPOLINES_3: [DirectFn; 64] = direct_fn_table_64!(192);
static DIRECT_TRAMPOLINES_4: [DirectFn; 64] = direct_fn_table_64!(256);
static DIRECT_TRAMPOLINES_5: [DirectFn; 64] = direct_fn_table_64!(320);
static DIRECT_TRAMPOLINES_6: [DirectFn; 64] = direct_fn_table_64!(384);
static DIRECT_TRAMPOLINES_7: [DirectFn; 64] = direct_fn_table_64!(448);

fn direct_trampoline_ptr(idx: usize) -> *const c_void {
    let f: DirectFn = match idx / 64 {
        0 => DIRECT_TRAMPOLINES_0[idx % 64],
        1 => DIRECT_TRAMPOLINES_1[idx % 64],
        2 => DIRECT_TRAMPOLINES_2[idx % 64],
        3 => DIRECT_TRAMPOLINES_3[idx % 64],
        4 => DIRECT_TRAMPOLINES_4[idx % 64],
        5 => DIRECT_TRAMPOLINES_5[idx % 64],
        6 => DIRECT_TRAMPOLINES_6[idx % 64],
        7 => DIRECT_TRAMPOLINES_7[idx % 64],
        _ => unreachable!(),
    };
    f as *const c_void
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

unsafe extern "C" fn helper_ivar_get(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let id = rt.slots[slot_id].ids[idx];
    rb_ivar_get(recv as VALUE, id) as i64
}

unsafe extern "C" fn helper_ivar_set(ctx: *mut VmContext, val: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let id = rt.slots[slot_id].ids[idx];
    let recv = (*ctx).self_val as VALUE;
    rb_ivar_set(recv, id, val as VALUE);
    val
}

unsafe extern "C" fn helper_const_get(ctx: *mut VmContext, key: i64, _unused: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let entry = &rt.slots[slot_id].const_paths[idx];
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
    rb_str_dup(rt.slots[slot_id].literals[idx]) as i64
}

unsafe extern "C" fn helper_send0(ctx: *mut VmContext, recv: i64, key: i64) -> i64 {
    let rt = rt_state(ctx);
    let (slot_id, idx) = unpack_key(key);
    let send = &rt.slots[slot_id].sends[idx];
    if send.is_fcall {
        rb_funcallv(recv as VALUE, send.mid, 0, core::ptr::null()) as i64
    } else {
        rb_funcallv_public(recv as VALUE, send.mid, 0, core::ptr::null()) as i64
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
    if send.is_fcall {
        rb_funcallv(recv as VALUE, send.mid, count as c_int, argv.as_ptr()) as i64
    } else {
        rb_funcallv_public(recv as VALUE, send.mid, count as c_int, argv.as_ptr()) as i64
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
    let h = rb_hash_new();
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
        || matches!(lhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
        || matches!(rhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
    {
        return if lhs == rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
    let r = rhs as VALUE;
    rb_funcallv(lhs as VALUE, rt.op_ids[3], 1, &r) as i64
}

unsafe extern "C" fn helper_opt_neq(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    if ((lhs & rhs & 1) != 0)
        || matches!(lhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
        || matches!(rhs, RUBY_QNIL | RUBY_QTRUE | RUBY_QFALSE)
    {
        return if lhs != rhs { RUBY_QTRUE } else { RUBY_QFALSE };
    }
    let rt = rt_state(ctx);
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

unsafe fn register_cruby_helpers(engine: &mut CodeKvEngine) {
    let helpers: [crate::dispatch::SlotFn; 19] = [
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
            YarvOp::GetIvar(name) | YarvOp::SetIvar(name) => {
                tbl.ids.push(intern_bytes(name));
            }
            YarvOp::PutSym(name) => {
                let sym = rb_id2sym(intern_bytes(name));
                rb_gc_register_mark_object(sym);
                tbl.literals.push(sym);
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
            YarvOp::GetConstPath {
                is_absolute,
                segments,
            } => {
                let ids = segments.iter().map(|s| intern_bytes(s)).collect();
                tbl.const_paths.push(ConstPathEntry {
                    is_absolute: *is_absolute,
                    owner_chain: owner_chain.clone(),
                    ids,
                });
            }
            YarvOp::SendRt {
                argc,
                is_fcall,
                mid,
            } => {
                tbl.sends.push(SendEntry {
                    mid: intern_bytes(mid),
                    argc: *argc,
                    is_fcall: *is_fcall,
                });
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
    for entry in &DIRECT_SLOTS {
        if entry.handle.load(Ordering::Acquire) == handle {
            entry
                .dispatch_ptr
                .store(core::ptr::null_mut(), Ordering::Release);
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
    let mut reg = registry().lock().unwrap();
    let Some(holder) = reg.engines.get_mut(&handle) else {
        return int2fix(0) as VALUE;
    };
    match holder.engine.invalidate(slot_id) {
        Ok(list) => int2fix(list.len() as i64) as VALUE,
        Err(_) => int2fix(-1) as VALUE,
    }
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
    let arity = fix2int(arity_val as i64);
    if !(0..=2).contains(&arity) {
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
    entry.orig_mid.store(orig_mid, Ordering::Relaxed);
    entry.expected_argc.store(arity as u8, Ordering::Relaxed);
    entry.dispatch_ptr.store(dispatch_ptr, Ordering::Release);

    let mut c_name = Vec::with_capacity(mid_name.len() + 1);
    c_name.extend_from_slice(mid_name.as_bytes());
    c_name.push(0);
    rb_define_method(
        klass_val,
        c_name.as_ptr().cast(),
        direct_trampoline_ptr(idx),
        -1,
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
    iseq.ops.iter().all(|op| {
        !matches!(
            op,
            YarvOp::GetIvar(_)
                | YarvOp::SetIvar(_)
                | YarvOp::GetConstPath { .. }
                | YarvOp::SendRt { .. }
                | YarvOp::SendSelfSlot { .. }
                | YarvOp::NewArray(_)
                | YarvOp::NewHash(_)
                | YarvOp::PutSym(_)
                | YarvOp::PutStrFrozen(_)
                | YarvOp::PutStrMut(_)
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
