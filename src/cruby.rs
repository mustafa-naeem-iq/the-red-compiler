use core::ffi::{c_char, c_int, c_void, CStr};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use crate::engine::{CodeKvEngine, PaintOutcome};
use crate::hash::{SlotId, SlotKey};
use crate::runtime_lifter::RuntimeCatalog;
use crate::slab::CoatQuality;
use crate::yarv::{
    compile_yarv_with_runtime, fix2int, int2fix, parse_yarv_text, YarvError, RUBY_QFALSE,
    RUBY_QNIL, RUBY_QTRUE, RUBY_QUNDEF,
};

pub type VALUE = usize;
pub type ID = usize;

extern "C" {
    fn rb_define_module(name: *const c_char) -> VALUE;
    fn rb_define_module_function(
        klass: VALUE,
        mid: *const c_char,
        func: *const c_void,
        argc: c_int,
    );
    fn rb_string_value_cstr(ptr: *mut VALUE) -> *const c_char;
    fn rb_intern2(name: *const c_char, len: isize) -> ID;
    fn rb_funcallv(recv: VALUE, mid: ID, argc: c_int, argv: *const VALUE) -> VALUE;
}

struct Registry {
    next_handle: u32,
    engines: BTreeMap<u32, CodeKvEngine>,
    ids: Vec<ID>,
}

impl Registry {
    fn new() -> Self {
        Self {
            next_handle: 1,
            engines: BTreeMap::new(),
            ids: Vec::new(),
        }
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

    let engine = match CodeKvEngine::open(path, max_slots, arena_cap) {
        Ok(e) => e,
        Err(_) => return RUBY_QNIL as VALUE,
    };

    let mut reg = registry().lock().unwrap();
    let handle = reg.next_handle;
    reg.next_handle = reg.next_handle.wrapping_add(1).max(1);
    reg.engines.insert(handle, engine);
    int2fix(handle as i64) as VALUE
}

unsafe extern "C" fn cruby_close(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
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
        .map(|e| e.quality(slot_id) as i64)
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
) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let slot_id = fix2int(slot_id_val as i64) as SlotId;
    let ns = ruby_str(ns_val);
    let yarv = ruby_str(yarv_val);
    let epoch = fix2int(epoch_val as i64) as u64;
    let expected = SlotKey::from_parts(&ns, yarv.as_bytes(), epoch);

    let reg = registry().lock().unwrap();
    let matched = reg
        .engines
        .get(&handle)
        .and_then(|e| e.active_key(slot_id))
        .is_some_and(|k| k == expected);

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
    let ir = match compile_yarv_with_runtime(&iseq, mri_runtime()) {
        Ok(ir) => ir,
        Err(YarvError::UnsupportedArity(_)) => return int2fix(0) as VALUE,
        Err(_) => return int2fix(-1) as VALUE,
    };

    let key = SlotKey::from_parts(&ns, yarv.as_bytes(), epoch);
    let mut reg = registry().lock().unwrap();
    let Some(engine) = reg.engines.get_mut(&handle) else {
        return int2fix(-1) as VALUE;
    };
    match engine.paint_tiered(slot_id, key, quality, &ir) {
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
    let Some(engine) = reg.engines.get_mut(&handle) else {
        return int2fix(0) as VALUE;
    };
    match engine.invalidate(slot_id) {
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
        let res = if let Some(engine) = reg.engines.get(&handle) {
            let (out, _hits) = engine.call(slot_id, a_val as i64, b_val as i64, RUBY_QUNDEF);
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
    let Some(engine) = reg.engines.get_mut(&handle) else {
        return int2fix(-1) as VALUE;
    };
    match engine.compact() {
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
        .and_then(|e| e.slab_file_len().ok())
        .unwrap_or(0);
    int2fix(bytes as i64) as VALUE
}

unsafe extern "C" fn cruby_arena_bytes(_mod: VALUE, handle_val: VALUE) -> VALUE {
    let handle = fix2int(handle_val as i64) as u32;
    let reg = registry().lock().unwrap();
    let bytes = reg
        .engines
        .get(&handle)
        .map(|e| e.arena_used())
        .unwrap_or(0);
    int2fix(bytes as i64) as VALUE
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
        5,
    );
    rb_define_module_function(
        m,
        c"paint_yarv".as_ptr(),
        cruby_paint_yarv as *const c_void,
        6,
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
}
