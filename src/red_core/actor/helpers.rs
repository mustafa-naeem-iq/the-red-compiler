use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::diagnostics::BacktraceFrame;
use crate::dispatch::{SlotFn, VmContext};
use crate::hash::SlotId;
use crate::io_reactor::SocketId;
use crate::value::{
    intern_symbol, symbol_name, ActorHeap, DetachedValue, HeapError, HeapObject, RedValue,
    RED_FALSE, RED_NIL, RED_TRUE, RED_UNDEF,
};

use super::runtime::ActorSystemInner;
use super::{
    ActorCrashInfo, ActorId, DispatchTarget, ExitReason, ReceiveFilter, SlotDebugInfo,
    SuspendRequest, MAX_PREEMPT_YIELD_DEPTH, WORKER_IDX,
};

pub const ACTOR_HELPER_SELF_PID: u16 = 0;
pub const ACTOR_HELPER_SEND: u16 = 1;
pub const ACTOR_HELPER_SPAWN: u16 = 2;
pub const ACTOR_HELPER_HEAP_ALLOC: u16 = 3;
pub const ACTOR_HELPER_HEAP_LOAD: u16 = 4;
pub const ACTOR_HELPER_HEAP_STORE: u16 = 5;
pub const ACTOR_HELPER_CRASH: u16 = 6;
pub const ACTOR_HELPER_MRI_TO_ZEND: u16 = 7;
pub const ACTOR_HELPER_ZEND_TO_MRI: u16 = 8;
pub const ACTOR_HELPER_SEND_VAL: u16 = 9;
pub const ACTOR_HELPER_STR_FROM_SYM: u16 = 10;
pub const ACTOR_HELPER_STR_CONCAT: u16 = 11;
pub const ACTOR_HELPER_STR_PUSH: u16 = 12;
pub const ACTOR_HELPER_STR_LEN: u16 = 13;
pub const ACTOR_HELPER_STR_FREEZE: u16 = 14;
pub const ACTOR_HELPER_ARR_NEW: u16 = 15;
pub const ACTOR_HELPER_ARR_PUSH: u16 = 16;
pub const ACTOR_HELPER_ARR_GET: u16 = 17;
pub const ACTOR_HELPER_PUSH_ARG: u16 = 18;
pub const ACTOR_HELPER_ARR_SET: u16 = 19;
pub const ACTOR_HELPER_ARR_LEN: u16 = 20;
pub const ACTOR_HELPER_MAP_NEW: u16 = 21;
pub const ACTOR_HELPER_MAP_GET: u16 = 22;
pub const ACTOR_HELPER_MAP_SET: u16 = 23;
pub const ACTOR_HELPER_MAP_LEN: u16 = 24;
pub const ACTOR_HELPER_OBJ_NEW: u16 = 25;
pub const ACTOR_HELPER_OBJ_GET_FIELD: u16 = 26;
pub const ACTOR_HELPER_OBJ_SET_FIELD: u16 = 27;
pub const ACTOR_HELPER_VAL_EQ: u16 = 28;
pub const ACTOR_HELPER_TYPE_OF: u16 = 29;
pub const ACTOR_HELPER_PHP_TRUTHY: u16 = 30;
pub const ACTOR_HELPER_PHP_ADD: u16 = 31;
pub const ACTOR_HELPER_SEND_AFTER: u16 = 32;
pub const ACTOR_HELPER_TCP_WRITE: u16 = 33;
pub const ACTOR_HELPER_TCP_CLOSE: u16 = 34;
pub const ACTOR_HELPER_TCP_LISTEN: u16 = 35;
pub const ACTOR_HELPER_TCP_LOCAL_PORT: u16 = 36;
pub const ACTOR_HELPER_PUTS: u16 = 37;
pub const ACTOR_HELPER_TO_STR: u16 = 38;
pub const ACTOR_HELPER_STR_CONTAINS: u16 = 39;
pub const ACTOR_HELPER_LEN: u16 = 40;
pub const ACTOR_HELPER_PUSH: u16 = 41;
pub const ACTOR_HELPER_INDEX_GET: u16 = 42;
pub const ACTOR_HELPER_INDEX_SET: u16 = 43;
pub const ACTOR_HELPER_INT_DIV: u16 = 44;
pub const ACTOR_HELPER_INT_MOD: u16 = 45;
pub const ACTOR_HELPER_NIF_CALL_SYNC: u16 = 46;
pub const ACTOR_HELPER_NIF_CALL_ASYNC: u16 = 47;
pub const ACTOR_HELPER_REGISTER: u16 = 48;
pub const ACTOR_HELPER_WHEREIS: u16 = 49;
pub const ACTOR_HELPER_SPAWN_SUPERVISED: u16 = 50;
pub const ACTOR_HELPER_TCP_CONNECT: u16 = 51;
pub const ACTOR_HELPER_FLOAT_FROM_BITS: u16 = 52;
pub const ACTOR_HELPER_RUBY_ADD: u16 = 53;
pub const ACTOR_HELPER_RUBY_SUB: u16 = 54;
pub const ACTOR_HELPER_RUBY_MUL: u16 = 55;
pub const ACTOR_HELPER_RUBY_DIV: u16 = 56;
pub const ACTOR_HELPER_RUBY_LT: u16 = 57;
pub const ACTOR_HELPER_POP_ARG: u16 = 58;
pub const ACTOR_HELPER_OBJ_CLASS: u16 = 59;
pub const ACTOR_HELPER_RAISE: u16 = 60;
pub const ACTOR_HELPER_RESCUE_ENTER: u16 = 61;
pub const ACTOR_HELPER_RESCUE_EXIT: u16 = 62;
pub const ACTOR_HELPER_TAKE_EXC: u16 = 63;
pub const ACTOR_HELPER_HAS_EXC: u16 = 64;
pub const ACTOR_HELPER_STR_SPLIT: u16 = 65;
pub const ACTOR_HELPER_STR_STRIP: u16 = 66;
pub const ACTOR_HELPER_ARR_JOIN: u16 = 67;
pub const ACTOR_HELPER_STR_STARTS_WITH: u16 = 68;
pub const ACTOR_HELPER_STR_ENDS_WITH: u16 = 69;
pub const ACTOR_HELPER_STR_REPLACE: u16 = 70;
pub const ACTOR_HELPER_TO_I: u16 = 71;
pub const ACTOR_HELPER_TO_F: u16 = 72;
pub const ACTOR_HELPER_MAP_KEYS: u16 = 73;
pub const ACTOR_HELPER_MAP_VALUES: u16 = 74;
pub const ACTOR_HELPER_MAP_DELETE: u16 = 75;
pub const ACTOR_HELPER_EMPTY: u16 = 76;
pub const ACTOR_HELPER_HAS_KEY: u16 = 77;
pub const ACTOR_HELPER_LINK: u16 = 78;
pub const ACTOR_HELPER_TRAP_EXIT: u16 = 79;
pub const ACTOR_HELPER_PORT_CALL: u16 = 80;
pub const ACTOR_HELPER_PORT_CALL_ASYNC: u16 = 81;
pub const ACTOR_HELPER_TLS_LISTEN: u16 = 82;
pub const ACTOR_HELPER_CLOSURE_NEW: u16 = 83;
pub const ACTOR_HELPER_CLOSURE_ENV_GET: u16 = 84;
pub const ACTOR_HELPER_CLOSURE_CALL: u16 = 85;
pub const ACTOR_HELPER_BLOCK_PUSH: u16 = 86;
pub const ACTOR_HELPER_BLOCK_POP: u16 = 87;
pub const ACTOR_HELPER_BLOCK_CURRENT: u16 = 88;
pub const ACTOR_HELPER_RECV_TRY: u16 = 89;
pub const ACTOR_HELPER_CORO_SUSPEND: u16 = 90;
pub const ACTOR_HELPER_CORO_TAKE_FRAME: u16 = 91;
pub const ACTOR_HELPER_MONITOR: u16 = 92;
pub const ACTOR_HELPER_NODE_CONNECT: u16 = 93;
pub const ACTOR_HELPER_WHEREIS_REMOTE: u16 = 94;
pub const ACTOR_HELPER_NODE_SELF: u16 = 95;
pub const ACTOR_HELPER_NODES: u16 = 96;
pub const ACTOR_HELPER_OBJ_NEW_SIZED: u16 = 97;
pub const ACTOR_HELPER_OBJ_GET_SLOT: u16 = 98;
pub const ACTOR_HELPER_OBJ_SET_SLOT: u16 = 99;
pub const ACTOR_HELPER_RUBY_CLASS: u16 = 100;
pub const ACTOR_HELPER_IS_A: u16 = 101;
pub const ACTOR_HELPER_RANGE_NEW: u16 = 102;
pub const ACTOR_HELPER_RANGE_NEW_EXCL: u16 = 103;
pub const ACTOR_HELPER_RANGE_TO_A: u16 = 104;
pub const ACTOR_HELPER_INCLUDE: u16 = 105;
pub const ACTOR_HELPER_RANGE_BOUNDS: u16 = 106;
pub const ACTOR_HELPER_REGEX_NEW: u16 = 107;
pub const ACTOR_HELPER_REGEX_MATCH_INDEX: u16 = 108;
pub const ACTOR_HELPER_REGEX_MATCH: u16 = 109;
pub const ACTOR_HELPER_REGEX_MATCH_BOOL: u16 = 110;
pub const ACTOR_HELPER_REGEX_SCAN: u16 = 111;
pub const ACTOR_HELPER_REGEX_SUB: u16 = 112;
pub const ACTOR_HELPER_REGEX_GSUB: u16 = 113;
pub const ACTOR_HELPER_REGEX_SOURCE: u16 = 114;
pub const ACTOR_HELPER_ARG_COUNT: u16 = 115;
pub const ACTOR_HELPER_PUSH_ARGS_ARRAY: u16 = 116;
pub const ACTOR_HELPER_MAP_MERGE: u16 = 117;
pub const ACTOR_HELPER_ARR_EXTEND: u16 = 118;
pub const ACTOR_HELPER_ARR_SLICE: u16 = 119;
pub const ACTOR_HELPER_HTTP_PARSE_STREAM: u16 = 120;
pub const ACTOR_HELPER_HTTP_PARSE_REQUEST: u16 = 121;
pub const ACTOR_HELPER_MAP_NEW_DEFAULT: u16 = 122;
pub const ACTOR_HELPER_MAP_CLEAR: u16 = 123;
pub const ACTOR_HELPER_REGEX_QUOTE: u16 = 124;
pub const ACTOR_HELPER_STR_LJUST: u16 = 125;
pub const ACTOR_HELPER_OBJ_IVAR_DEFINED: u16 = 126;
pub const ACTOR_HELPER_BIT_SHL: u16 = 127;
pub const ACTOR_HELPER_BIT_SHR: u16 = 128;
pub const ACTOR_HELPER_MAP_ENTRY_KEY: u16 = 129;
pub const ACTOR_HELPER_MAP_ENTRY_VAL: u16 = 130;
pub const ACTOR_HELPER_DYNAMIC_SEND: u16 = 131;
pub const ACTOR_HELPER_DYNAMIC_RESPOND_TO: u16 = 132;
pub const ACTOR_HELPER_FRAME_PUSH: u16 = 133;
pub const ACTOR_HELPER_FRAME_POP: u16 = 134;
pub const ACTOR_HELPER_SET_LINE: u16 = 135;


pub const ACTOR_ABORT_SENTINEL: i64 = i64::MIN + 0x24;
const MAX_ARG_STACK: usize = 256;
const MAX_BLOCK_STACK: usize = 256;

pub(super) struct ActorExecCtx<'a> {
    pub(super) system: &'a ActorSystemInner,
    pub(super) pid: ActorId,
    pub(super) heap: ActorHeap,
    pub(super) arg_stack: Vec<i64>,
    pub(super) block_stack: Vec<i64>,
    pub(super) killed: Arc<AtomicBool>,
    pub(super) max_total_reductions: Option<u64>,
    pub(super) used_reductions: u64,
    pub(super) crashed: Option<ExitReason>,
    pub(super) crash_info: Option<ActorCrashInfo>,
    pub(super) call_stack: Vec<(u32, u32)>,
    pub(super) current_slot: SlotId,
    pub(super) current_line: u32,
    pub(super) dispatch_snapshot: Arc<HashMap<(u32, u32), DispatchTarget>>,
    pub(super) slot_debug_snapshot: Arc<HashMap<SlotId, SlotDebugInfo>>,
    pub(super) yield_depth: u8,
    pub(super) rescue_depth: u32,
    pub(super) exception_pending: Option<RedValue>,
    pub(super) resume_frame: Option<RedValue>,
    pub(super) suspended: Option<SuspendRequest>,
}

#[inline(always)]
unsafe fn exec_ctx<'a>(ctx: *mut VmContext) -> &'a mut ActorExecCtx<'a> {
    &mut *((*ctx).runtime_data as *mut ActorExecCtx<'a>)
}

pub(super) fn build_backtrace(e: &ActorExecCtx) -> Vec<BacktraceFrame> {
    let mut frames = Vec::with_capacity(e.call_stack.len() + 1);
    let resolve = |slot_id: SlotId, line: u32| -> BacktraceFrame {
        if let Some(info) = e.slot_debug_snapshot.get(&slot_id) {
            BacktraceFrame {
                name: info.name.clone(),
                file: info.file.clone(),
                line: if line > 0 {
                    line as usize
                } else {
                    info.def_line
                },
            }
        } else {
            BacktraceFrame {
                name: format!("<slot {slot_id}>"),
                file: "<unknown>".to_string(),
                line: line as usize,
            }
        }
    };
    if e.call_stack.is_empty() {
        frames.push(resolve(e.current_slot, e.current_line));
    } else {
        let mut iter = e.call_stack.iter().rev();
        if let Some(&(top_slot, top_line)) = iter.next() {
            let line = if e.current_line > 0 {
                e.current_line
            } else {
                top_line
            };
            frames.push(resolve(top_slot, line));
        }
        for &(slot_id, line) in iter {
            frames.push(resolve(slot_id, line));
        }
    }
    frames
}

#[inline(always)]
unsafe fn fail_actor(ctx: *mut VmContext, e: &mut ActorExecCtx, code: i64) -> i64 {
    e.crashed = Some(ExitReason::Crashed(code));
    (*ctx).reductions = 0;
    ACTOR_ABORT_SENTINEL
}

#[inline(always)]
unsafe fn fail_actor_with_info(
    ctx: *mut VmContext,
    e: &mut ActorExecCtx,
    code: i64,
    kind: &str,
    message: String,
) -> i64 {
    if e.crash_info.is_none() {
        e.crash_info = Some(ActorCrashInfo {
            code,
            kind: kind.to_string(),
            message,
            backtrace: build_backtrace(e),
        });
    }
    fail_actor(ctx, e, code)
}

#[inline(always)]
unsafe fn fail_actor_oom(ctx: *mut VmContext, e: &mut ActorExecCtx) -> i64 {
    let msg = format!(
        "actor heap limit exceeded ({} / {} objects)",
        e.heap.object_count(),
        e.heap.max_objects()
    );
    fail_actor_with_info(ctx, e, -3, "HeapLimitExceeded", msg)
}

#[inline(always)]
unsafe fn fail_heap_err(
    ctx: *mut VmContext,
    e: &mut ActorExecCtx,
    err: HeapError,
    fallback_code: i64,
) -> i64 {
    if err == HeapError::OutOfMemory {
        fail_actor_oom(ctx, e)
    } else {
        fail_actor(ctx, e, fallback_code)
    }
}

fn decode_sym_or_id(raw: i64) -> u32 {
    RedValue(raw).as_symbol().unwrap_or(raw as u32)
}

fn decode_actor_id(raw: i64) -> Option<ActorId> {
    if let Some(p) = RedValue(raw).as_pid() {
        (p > 0).then_some(ActorId(p))
    } else if raw > 0 {
        Some(ActorId(raw as u64))
    } else {
        None
    }
}

fn detach_value_for_send(e: &ActorExecCtx, val: i64) -> Result<DetachedValue, ()> {
    let rv = RedValue(val);
    if let Some(f) = rv.as_flonum() {
        Ok(DetachedValue::Float(f))
    } else if rv.is_heap_handle() && e.heap.get(rv).is_some() {
        e.heap.detach(rv).map_err(|_| ())
    } else {
        Ok(DetachedValue::Imm(val))
    }
}

unsafe extern "C" fn helper_self_pid(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    exec_ctx(ctx).pid.0 as i64
}

unsafe extern "C" fn helper_send(ctx: *mut VmContext, target_pid: i64, value: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(target) = decode_actor_id(target_pid) else {
        return 0;
    };
    let Ok(payload) = detach_value_for_send(e, value) else {
        let _ = fail_actor(ctx, e, -3);
        return 0;
    };
    if e.system.send_detached(e.pid, target, payload) {
        1
    } else {
        0
    }
}

unsafe extern "C" fn helper_spawn(ctx: *mut VmContext, slot_id: i64, init_state: i64) -> i64 {
    let e = exec_ctx(ctx);
    if slot_id < 0 || slot_id > u32::MAX as i64 {
        return 0;
    }
    e.system.spawn(slot_id as SlotId, init_state).0 as i64
}

unsafe extern "C" fn helper_heap_alloc(ctx: *mut VmContext, words: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if words < 0 {
        return -1;
    }
    e.heap
        .alloc_words(words as usize)
        .map(|o| o as i64)
        .unwrap_or(-1)
}

unsafe extern "C" fn helper_heap_load(ctx: *mut VmContext, offset: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 {
        let _ = fail_actor(ctx, e, -2);
        return 0;
    }
    match e.heap.load_word(offset as usize) {
        Some(v) => v,
        None => {
            let _ = fail_actor(ctx, e, -2);
            0
        }
    }
}

unsafe extern "C" fn helper_heap_store(ctx: *mut VmContext, offset: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    if offset < 0 {
        let _ = fail_actor(ctx, e, -2);
        return 0;
    }
    match e.heap.store_word(offset as usize, val) {
        Some(v) => v,
        None => {
            let _ = fail_actor(ctx, e, -2);
            0
        }
    }
}

unsafe extern "C" fn helper_crash(ctx: *mut VmContext, reason: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    fail_actor(ctx, e, reason)
}

unsafe extern "C" fn helper_mri_to_zend(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 1;
    (((n as u64) << 4) | 4) as i64
}

unsafe extern "C" fn helper_zend_to_mri(_ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let n = v >> 4;
    (((n as u64) << 1) | 1) as i64
}

unsafe extern "C" fn helper_str_from_sym(ctx: *mut VmContext, sym_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = decode_sym_or_id(sym_raw);
    let Some(name) = symbol_name(sym_id) else {
        return fail_actor(ctx, e, -4);
    };
    e.heap
        .alloc_str(name)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_concat(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_concat(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_push(ctx: *mut VmContext, target: i64, suffix: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_push(RedValue(target), RedValue(suffix))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -5))
}

unsafe extern "C" fn helper_str_len(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_len(RedValue(target))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_str_freeze(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_freeze(RedValue(target))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -4))
}

unsafe extern "C" fn helper_arr_new(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_array(Vec::new())
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -6))
}

unsafe extern "C" fn helper_arr_push(ctx: *mut VmContext, arr: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_push(RedValue(arr), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -6))
}

unsafe extern "C" fn helper_arr_get(ctx: *mut VmContext, arr: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -6);
    };
    e.heap
        .arr_get(RedValue(arr), idx)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_push_arg(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.arg_stack.len() >= MAX_ARG_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.arg_stack.push(val);
    0
}

unsafe extern "C" fn helper_arr_set(ctx: *mut VmContext, arr: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -6);
    };
    e.heap
        .arr_set(RedValue(arr), idx, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_arr_len(ctx: *mut VmContext, arr: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_len(RedValue(arr))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_map_new(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_map(Vec::new())
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_get(ctx: *mut VmContext, map: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_get(RedValue(map), RedValue(key))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_set(ctx: *mut VmContext, map: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .map_set(RedValue(map), RedValue(key), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_len(ctx: *mut VmContext, map: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_len(RedValue(map))
        .map(|len| RedValue::from_int(len as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_obj_new(ctx: *mut VmContext, class_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let class_id = decode_sym_or_id(class_raw);
    e.heap
        .alloc_object(class_id)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -9))
}

unsafe extern "C" fn helper_obj_get_field(ctx: *mut VmContext, obj: i64, field_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let field_id = decode_sym_or_id(field_raw);
    e.heap
        .obj_get_field(RedValue(obj), field_id)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_set_field(ctx: *mut VmContext, obj: i64, field_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let field_id = decode_sym_or_id(field_raw);
    e.heap
        .obj_set_field(RedValue(obj), field_id, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_new_sized(
    ctx: *mut VmContext,
    class_raw: i64,
    shape_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let class_id = decode_sym_or_id(class_raw);
    let Some(shape_i) = RedValue(shape_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if shape_i < 0 || shape_i > u32::MAX as i64 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .alloc_object_with_shape(class_id, shape_i as u32)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_get_slot(ctx: *mut VmContext, obj: i64, slot_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_idx) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if slot_idx < 0 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .obj_get_slot(RedValue(obj), slot_idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_obj_set_slot(ctx: *mut VmContext, obj: i64, slot_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(slot_idx) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -9);
    };
    if slot_idx < 0 {
        return fail_actor(ctx, e, -9);
    }
    e.heap
        .obj_set_slot(RedValue(obj), slot_idx as usize, RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -9))
}

unsafe extern "C" fn helper_ruby_class(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let cls_sym = e.heap.ruby_class_sym(RedValue(val));
    RedValue::from_symbol(cls_sym).0
}

unsafe extern "C" fn helper_is_a(ctx: *mut VmContext, val: i64, target_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let target_sym = decode_sym_or_id(target_raw);
    RedValue::from_bool(e.heap.is_a(RedValue(val), target_sym)).0
}

unsafe extern "C" fn helper_range_new_common(
    ctx: *mut VmContext,
    start_raw: i64,
    end_raw: i64,
    exclusive: bool,
) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(start), Some(end)) = (RedValue(start_raw).as_int(), RedValue(end_raw).as_int())
    else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .alloc_range(start, end, exclusive)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_range_new(ctx: *mut VmContext, start_raw: i64, end_raw: i64) -> i64 {
    helper_range_new_common(ctx, start_raw, end_raw, false)
}

unsafe extern "C" fn helper_range_new_excl(
    ctx: *mut VmContext,
    start_raw: i64,
    end_raw: i64,
) -> i64 {
    helper_range_new_common(ctx, start_raw, end_raw, true)
}

unsafe extern "C" fn helper_range_to_a(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .range_to_a(RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_include(ctx: *mut VmContext, recv: i64, item: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_include(RedValue(recv), RedValue(item))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_range_bounds(ctx: *mut VmContext, val: i64, kind_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(kind) = RedValue(kind_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .range_bounds(RedValue(val), kind)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_new(ctx: *mut VmContext, pat_raw: i64, flags_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(pat) = e.heap.str_bytes(RedValue(pat_raw)).map(|s| s.to_string()) else {
        return fail_actor(ctx, e, -4);
    };
    let flags = RedValue(flags_raw).as_int().unwrap_or(0) as u8;
    e.heap
        .alloc_regex(pat, flags)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| {
            if e.rescue_depth > 0 {
                if let Ok(msg) = e.heap.alloc_str("RegexpError: invalid regular expression") {
                    e.exception_pending = Some(msg);
                    return RED_UNDEF;
                }
            }
            fail_actor(ctx, e, -12)
        })
}

unsafe extern "C" fn helper_regex_match_index(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_index(RedValue(lhs), RedValue(rhs))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_match(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_array(RedValue(lhs), RedValue(rhs))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_match_bool(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_match_bool(RedValue(lhs), RedValue(rhs))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_scan(ctx: *mut VmContext, s_raw: i64, re_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_scan(RedValue(s_raw), RedValue(re_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_regex_sub(ctx: *mut VmContext, s_raw: i64, pat_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .regex_or_str_sub(RedValue(s_raw), RedValue(pat_raw), RedValue(rep_raw), false)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_regex_gsub(ctx: *mut VmContext, s_raw: i64, pat_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .regex_or_str_sub(RedValue(s_raw), RedValue(pat_raw), RedValue(rep_raw), true)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_regex_source(ctx: *mut VmContext, re_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .regex_source(RedValue(re_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_arg_count(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_int(e.arg_stack.len() as i64).0
}

unsafe extern "C" fn helper_push_args_array(ctx: *mut VmContext, arr_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(items) = e.heap.array_items_cloned(RedValue(arr_raw)) else {
        return fail_actor(ctx, e, -6);
    };
    if e.arg_stack.len() + items.len() > MAX_ARG_STACK {
        return fail_actor(ctx, e, -7);
    }
    let count = items.len();
    for item in items.into_iter().rev() {
        e.arg_stack.push(item.0);
    }
    RedValue::from_int(count as i64).0
}

unsafe extern "C" fn helper_map_merge(ctx: *mut VmContext, dst_raw: i64, src_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_merge_into(RedValue(dst_raw), RedValue(src_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_arr_extend(ctx: *mut VmContext, dst_raw: i64, src_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let items = if let Ok(v) = e.heap.array_items_cloned(RedValue(src_raw)) {
        v
    } else if let Ok(arr) = e.heap.range_to_a(RedValue(src_raw)) {
        match e.heap.array_items_cloned(arr) {
            Ok(v) => v,
            Err(_) => return fail_actor(ctx, e, -6),
        }
    } else {
        vec![RedValue(src_raw)]
    };
    for item in items {
        if e.heap.arr_push(RedValue(dst_raw), item).is_err() {
            return fail_actor(ctx, e, -6);
        }
    }
    dst_raw
}

unsafe extern "C" fn helper_arr_slice(ctx: *mut VmContext, arr_raw: i64, start_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let end_opt_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let Ok(items) = e.heap.array_items_cloned(RedValue(arr_raw)) else {
        return fail_actor(ctx, e, -6);
    };
    let len = items.len() as i64;
    let mut start = RedValue(start_raw).as_int().unwrap_or(0);
    if start < 0 {
        start = (len + start).max(0);
    }
    let end = if end_opt_raw == RED_NIL {
        len
    } else {
        let mut ev = RedValue(end_opt_raw).as_int().unwrap_or(len);
        if ev < 0 {
            ev = (len + ev).max(0);
        }
        ev.min(len)
    };
    let s = start.clamp(0, len) as usize;
    let en = end.clamp(s as i64, len) as usize;
    let slice = items[s..en].to_vec();
    e.heap
        .alloc_array(slice)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_val_eq(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.heap.values_equal(RedValue(a), RedValue(b))).0
}

unsafe extern "C" fn helper_type_of(ctx: *mut VmContext, a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_int(e.heap.type_of(RedValue(a))).0
}

unsafe extern "C" fn helper_php_truthy(ctx: *mut VmContext, a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.heap.php_is_truthy(RedValue(a))).0
}

unsafe extern "C" fn helper_php_add(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .php_add(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -10))
}

unsafe extern "C" fn helper_send_after(
    ctx: *mut VmContext,
    delay_ms_raw: i64,
    target_pid: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(delay_ms) = RedValue(delay_ms_raw).as_int() else {
        return RED_FALSE;
    };
    if delay_ms < 0 {
        return RED_FALSE;
    }
    let Some(target) = decode_actor_id(target_pid) else {
        return RED_FALSE;
    };
    let Ok(payload) = detach_value_for_send(e, val) else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    e.system.send_after_detached(
        e.pid,
        target,
        Duration::from_millis(delay_ms as u64),
        payload,
    );
    RED_TRUE
}

unsafe extern "C" fn helper_tcp_write(ctx: *mut VmContext, sock_raw: i64, data_val: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RedValue::from_int(-1).0;
    };
    if sock_num <= 0 {
        return RedValue::from_int(-1).0;
    }
    let Ok(bytes) = e.heap.str_raw_bytes(RedValue(data_val)) else {
        return fail_actor(ctx, e, -12);
    };
    match e.system.tcp_write(SocketId(sock_num as u64), bytes) {
        Ok(n) => RedValue::from_int(n as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_tcp_close(ctx: *mut VmContext, sock_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RED_FALSE;
    };
    if sock_num <= 0 {
        return RED_FALSE;
    }
    RedValue::from_bool(e.system.tcp_close(SocketId(sock_num as u64))).0
}

unsafe extern "C" fn helper_tcp_listen(
    ctx: *mut VmContext,
    port_raw: i64,
    handler_slot_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(port), Some(slot)) = (
        RedValue(port_raw).as_int(),
        RedValue(handler_slot_raw).as_int(),
    ) else {
        return RedValue::from_int(-1).0;
    };
    if !(0..=65535).contains(&port) || slot < 0 || slot > u32::MAX as i64 {
        return RedValue::from_int(-1).0;
    }
    let addr = format!("127.0.0.1:{port}");
    match e.system.tcp_listen_spawn(&addr, slot as SlotId) {
        Ok((sock_id, _)) => RedValue::from_int(sock_id.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_tcp_local_port(ctx: *mut VmContext, sock_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(sock_num) = RedValue(sock_raw).as_int() else {
        return RED_NIL;
    };
    if sock_num <= 0 {
        return RED_NIL;
    }
    match e.system.tcp_local_addr(SocketId(sock_num as u64)) {
        Some(addr) => RedValue::from_int(addr.port() as i64).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_puts(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let line = e.heap.format_value(RedValue(val));
    e.system.record_output(line);
    RED_NIL
}

unsafe extern "C" fn helper_to_str(ctx: *mut VmContext, val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let text = e.heap.format_value(RedValue(val));
    e.heap
        .alloc_str(text)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_contains(ctx: *mut VmContext, haystack: i64, needle: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_contains(RedValue(haystack), RedValue(needle))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_len(ctx: *mut VmContext, target: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_len(RedValue(target))
        .map(|n| RedValue::from_int(n as i64).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_push(ctx: *mut VmContext, target: i64, val: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .push_item(RedValue(target), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_index_get(ctx: *mut VmContext, target: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let tv = RedValue(target);
    let kv = RedValue(key);
    if matches!(
        e.heap.get(tv),
        Some(HeapObject::Str(_) | HeapObject::FrozenBin(_))
    ) {
        return e
            .heap
            .str_slice_by_key(tv, kv)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -6));
    }
    e.heap
        .index_get(tv, kv)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_index_set(ctx: *mut VmContext, target: i64, key: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(val) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .index_set(RedValue(target), RedValue(key), RedValue(val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_int_div(ctx: *mut VmContext, a_raw: i64, b_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(a), Some(b)) = (RedValue(a_raw).as_int(), RedValue(b_raw).as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    if b == 0 {
        return fail_actor(ctx, e, -11);
    }
    RedValue::from_int(a.wrapping_div(b)).0
}

unsafe extern "C" fn helper_int_mod(ctx: *mut VmContext, a_raw: i64, b_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let (Some(a), Some(b)) = (RedValue(a_raw).as_int(), RedValue(b_raw).as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    if b == 0 {
        return fail_actor(ctx, e, -11);
    }
    RedValue::from_int(a.wrapping_rem(b)).0
}

fn extract_nif_name(e: &ActorExecCtx, val: i64) -> Option<String> {
    let rv = RedValue(val);
    if let Some(sym_id) = rv.as_symbol() {
        return symbol_name(sym_id);
    }
    e.heap.str_bytes(rv).ok().map(|s| s.to_string())
}

fn detach_nif_args(e: &ActorExecCtx, args_val: i64) -> Result<Vec<DetachedValue>, ()> {
    let rv = RedValue(args_val);
    if rv.is_nil() {
        return Ok(Vec::new());
    }
    if let Some(HeapObject::Array(items)) = e.heap.get(rv) {
        let mut out = Vec::with_capacity(items.len());
        for &item in items {
            out.push(e.heap.detach(item).map_err(|_| ())?);
        }
        return Ok(out);
    }
    Ok(vec![detach_value_for_send(e, args_val)?])
}

pub(super) fn nif_error_map(msg: String) -> DetachedValue {
    DetachedValue::Map(vec![(
        DetachedValue::Str("error".to_string()),
        DetachedValue::Str(msg),
    )])
}

unsafe extern "C" fn helper_nif_call_sync(
    ctx: *mut VmContext,
    name_val: i64,
    args_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(name) = extract_nif_name(e, name_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(args) = detach_nif_args(e, args_val) else {
        return fail_actor(ctx, e, -3);
    };
    let detached = match e.system.nif_call_sync(&name, &args) {
        Ok(d) => d,
        Err(msg) => nif_error_map(msg),
    };
    e.heap
        .attach(detached)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -3))
}

unsafe extern "C" fn helper_nif_call_async(
    ctx: *mut VmContext,
    name_val: i64,
    args_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(tag_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(name) = extract_nif_name(e, name_val) else {
        return RED_FALSE;
    };
    let Ok(args) = detach_nif_args(e, args_val) else {
        return fail_actor(ctx, e, -3);
    };
    let reply_tag = if RedValue(tag_raw).is_nil() {
        None
    } else {
        let Ok(d) = detach_value_for_send(e, tag_raw) else {
            return fail_actor(ctx, e, -3);
        };
        Some(d)
    };
    RedValue::from_bool(e.system.nif_call_async(&name, args, e.pid, reply_tag)).0
}

unsafe extern "C" fn helper_register(ctx: *mut VmContext, sym_val: i64, pid_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = if let Some(id) = RedValue(sym_val).as_symbol() {
        id
    } else if let Ok(s) = e.heap.str_bytes(RedValue(sym_val)) {
        intern_symbol(s)
    } else {
        return RED_FALSE;
    };
    let Some(pid) = decode_actor_id(pid_raw) else {
        return RED_FALSE;
    };
    RedValue::from_bool(e.system.register_name(sym_id, pid)).0
}

unsafe extern "C" fn helper_whereis(ctx: *mut VmContext, sym_val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sym_id = if let Some(id) = RedValue(sym_val).as_symbol() {
        id
    } else if let Ok(s) = e.heap.str_bytes(RedValue(sym_val)) {
        intern_symbol(s)
    } else {
        return RED_NIL;
    };
    match e.system.whereis(sym_id) {
        Some(pid) => RedValue::from_pid(pid.0).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_spawn_supervised(
    ctx: *mut VmContext,
    slot_id: i64,
    init_state: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(max_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(max_r) = RedValue(max_raw).as_int() else {
        return 0;
    };
    if slot_id < 0 || slot_id > u32::MAX as i64 || max_r < 0 {
        return 0;
    }
    e.system
        .spawn_supervised(slot_id as SlotId, init_state, max_r as u32)
        .0 as i64
}

unsafe extern "C" fn helper_tcp_connect(ctx: *mut VmContext, addr_val: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(addr) = e.heap.str_bytes(RedValue(addr_val)) else {
        return RedValue::from_int(-1).0;
    };
    match e.system.tcp_connect(addr, e.pid) {
        Ok(sid) => RedValue::from_int(sid.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_float_from_bits(ctx: *mut VmContext, bits: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let f = f64::from_bits(bits as u64);
    e.heap
        .alloc_float(f)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_add(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_add(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_sub(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_sub(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_mul(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_mul(RedValue(a), RedValue(b))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_ruby_div(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.heap.ruby_div(RedValue(a), RedValue(b)) {
        Ok(rv) => rv.0,
        Err(HeapError::DivideByZero) => fail_actor(ctx, e, -11),
        Err(_) => fail_actor(ctx, e, -12),
    }
}

unsafe extern "C" fn helper_ruby_lt(ctx: *mut VmContext, a: i64, b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .ruby_lt(RedValue(a), RedValue(b))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_pop_arg(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.arg_stack.pop().unwrap_or(RED_UNDEF)
}

unsafe extern "C" fn helper_obj_class(ctx: *mut VmContext, obj: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.heap.obj_class_id(RedValue(obj)) {
        Some(cid) => RedValue::from_symbol(cid).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_raise(ctx: *mut VmContext, msg: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.rescue_depth > 0 {
        e.exception_pending = Some(RedValue(msg));
        RED_UNDEF
    } else {
        let message = e.heap.val_to_string_lossy(RedValue(msg));
        fail_actor_with_info(ctx, e, -20, "UncaughtException", message)
    }
}

unsafe extern "C" fn helper_rescue_enter(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.rescue_depth = e.rescue_depth.saturating_add(1);
    RED_NIL
}

unsafe extern "C" fn helper_rescue_exit(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.rescue_depth = e.rescue_depth.saturating_sub(1);
    RED_NIL
}

unsafe extern "C" fn helper_take_exc(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.exception_pending
        .take()
        .map(|rv| rv.0)
        .unwrap_or(RED_UNDEF)
}

unsafe extern "C" fn helper_has_exc(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    RedValue::from_bool(e.exception_pending.is_some()).0
}

unsafe extern "C" fn helper_str_split(ctx: *mut VmContext, s: i64, sep: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_split(RedValue(s), RedValue(sep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_strip(ctx: *mut VmContext, s: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_strip(RedValue(s))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_arr_join(ctx: *mut VmContext, arr: i64, sep: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .arr_join(RedValue(arr), RedValue(sep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_str_starts_with(ctx: *mut VmContext, s: i64, p: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_starts_with(RedValue(s), RedValue(p))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_ends_with(ctx: *mut VmContext, s: i64, p: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .str_ends_with(RedValue(s), RedValue(p))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_replace(ctx: *mut VmContext, s: i64, pat: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(rep) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    e.heap
        .str_replace(RedValue(s), RedValue(pat), RedValue(rep))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_to_i(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_to_i(RedValue(v))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_to_f(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_to_f(RedValue(v))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_map_keys(ctx: *mut VmContext, m: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_keys(RedValue(m))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_values(ctx: *mut VmContext, m: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_values(RedValue(m))
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_delete(ctx: *mut VmContext, m: i64, k: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_delete(RedValue(m), RedValue(k))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_empty(ctx: *mut VmContext, v: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .val_empty(RedValue(v))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_has_key(ctx: *mut VmContext, m: i64, k: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_has_key(RedValue(m), RedValue(k))
        .map(|b| RedValue::from_bool(b).0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_link(ctx: *mut VmContext, target_pid: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(raw) = RedValue(target_pid).as_pid().or_else(|| {
        RedValue(target_pid)
            .as_int()
            .and_then(|v| if v >= 0 { Some(v as u64) } else { None })
    }) else {
        return fail_actor(ctx, e, -12);
    };
    let ok = e.system.link(e.pid, ActorId(raw));
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_trap_exit(ctx: *mut VmContext, flag: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let enabled = RedValue(flag).is_ruby_truthy();
    let ok = e.system.set_trap_exit(e.pid, enabled);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_port_call(ctx: *mut VmContext, pool_val: i64, op_val: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(payload_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(timeout_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(pool) = extract_nif_name(e, pool_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Some(op) = extract_nif_name(e, op_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(payload) = detach_value_for_send(e, payload_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let timeout_ms =
        RedValue(timeout_raw)
            .as_int()
            .and_then(|v| if v > 0 { Some(v as u64) } else { None });
    let detached = match e.system.port_call_sync(&pool, &op, &payload, timeout_ms) {
        Ok(d) => d,
        Err(msg) => nif_error_map(msg),
    };
    e.heap
        .attach(detached)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -3))
}

unsafe extern "C" fn helper_port_call_async(
    ctx: *mut VmContext,
    pool_val: i64,
    op_val: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(payload_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(tag_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(timeout_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(pool) = extract_nif_name(e, pool_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Some(op) = extract_nif_name(e, op_val) else {
        return fail_actor(ctx, e, -13);
    };
    let Ok(payload) = detach_value_for_send(e, payload_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let reply_tag = if tag_raw == RED_NIL {
        None
    } else {
        let Ok(t) = detach_value_for_send(e, tag_raw) else {
            return fail_actor(ctx, e, -3);
        };
        Some(t)
    };
    let timeout_ms =
        RedValue(timeout_raw)
            .as_int()
            .and_then(|v| if v > 0 { Some(v as u64) } else { None });
    let ok = e
        .system
        .port_call_async(&pool, &op, payload, timeout_ms, e.pid, reply_tag);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_tls_listen(
    ctx: *mut VmContext,
    port_raw: i64,
    handler_slot_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(key_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let Some(cert_raw) = e.arg_stack.pop() else {
        return fail_actor(ctx, e, -7);
    };
    let (Some(port), Some(slot), Some(cert_path), Some(key_path)) = (
        RedValue(port_raw).as_int(),
        RedValue(handler_slot_raw).as_int(),
        extract_nif_name(e, cert_raw),
        extract_nif_name(e, key_raw),
    ) else {
        return RedValue::from_int(-1).0;
    };
    if !(0..=65535).contains(&port) || slot < 0 || slot > u32::MAX as i64 {
        return RedValue::from_int(-1).0;
    }
    let addr = format!("127.0.0.1:{port}");
    match e
        .system
        .tls_listen_spawn(&addr, &cert_path, &key_path, slot as SlotId)
    {
        Ok((sock_id, _)) => RedValue::from_int(sock_id.0 as i64).0,
        Err(_) => RedValue::from_int(-1).0,
    }
}

unsafe extern "C" fn helper_closure_new(
    ctx: *mut VmContext,
    slot_raw: i64,
    env_arr_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_id) = RedValue(slot_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    if slot_id < 0 || slot_id > u32::MAX as i64 {
        return fail_actor(ctx, e, -12);
    }
    let env = if RedValue(env_arr_raw).is_nil() {
        Vec::new()
    } else if let Some(HeapObject::Array(items)) = e.heap.get(RedValue(env_arr_raw)) {
        items.clone()
    } else {
        return fail_actor(ctx, e, -12);
    };
    e.heap
        .alloc_closure(slot_id as u32, env)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_closure_env_get(
    ctx: *mut VmContext,
    closure_raw: i64,
    idx_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -12);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .closure_env_get(RedValue(closure_raw), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -12))
}

unsafe extern "C" fn helper_closure_call(
    ctx: *mut VmContext,
    closure_raw: i64,
    argc_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(slot_id) = e.heap.closure_slot(RedValue(closure_raw)) else {
        if let Some(argc) = RedValue(argc_raw).as_int() {
            for _ in 0..argc.max(0) {
                let _ = e.arg_stack.pop();
            }
        }
        if e.rescue_depth > 0 {
            if let Ok(msg) = e.heap.alloc_str("TypeError: not a callable Proc") {
                e.exception_pending = Some(msg);
                return RED_UNDEF;
            }
        }
        return fail_actor(ctx, e, -20);
    };
    if (slot_id as usize) >= e.system.max_slots {
        return fail_actor(ctx, e, -20);
    }
    let fn_addr = (*(*ctx).dispatch_base.add(slot_id as usize)).load(Ordering::Acquire);
    if fn_addr == 0 {
        return fail_actor(ctx, e, -20);
    }
    let slot_fn: SlotFn = core::mem::transmute(fn_addr);
    slot_fn(ctx, closure_raw, argc_raw)
}

unsafe extern "C" fn helper_block_push(ctx: *mut VmContext, blk_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    if e.block_stack.len() >= MAX_BLOCK_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.block_stack.push(blk_raw);
    RED_NIL
}

unsafe extern "C" fn helper_block_pop(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let _ = e.block_stack.pop();
    RED_NIL
}

unsafe extern "C" fn helper_block_current(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    *e.block_stack.last().unwrap_or(&RED_NIL)
}

enum HttpRawBytes {
    Frozen(Arc<[u8]>),
    Owned(Vec<u8>),
}

unsafe fn helper_http_parse_impl(ctx: *mut VmContext, raw_val: i64, stream_mode: bool) -> i64 {
    let e = exec_ctx(ctx);
    let raw = match e.heap.get(RedValue(raw_val)) {
        Some(HeapObject::FrozenBin(b)) => HttpRawBytes::Frozen(Arc::clone(b)),
        Some(HeapObject::Str(s)) => HttpRawBytes::Owned(s.as_bytes().to_vec()),
        _ => {
            let msg = if stream_mode {
                "http_parse_stream expects string or FrozenBin"
            } else {
                "http_parse_request expects string or FrozenBin"
            };
            return e
                .heap
                .attach(nif_error_map(msg.to_string()))
                .map(|rv| rv.0)
                .unwrap_or_else(|_| fail_actor(ctx, e, -3));
        }
    };
    let slice: &[u8] = match &raw {
        HttpRawBytes::Frozen(b) => b.as_ref(),
        HttpRawBytes::Owned(v) => v.as_slice(),
    };
    match crate::nif::parse_http_bytes_into_heap(&mut e.heap, slice, stream_mode) {
        Ok(rv) => rv.0,
        Err(msg) => e
            .heap
            .attach(nif_error_map(msg))
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -3)),
    }
}

unsafe extern "C" fn helper_http_parse_stream(
    ctx: *mut VmContext,
    raw_val: i64,
    _b: i64,
) -> i64 {
    helper_http_parse_impl(ctx, raw_val, true)
}

unsafe extern "C" fn helper_http_parse_request(
    ctx: *mut VmContext,
    raw_val: i64,
    _b: i64,
) -> i64 {
    helper_http_parse_impl(ctx, raw_val, false)
}

unsafe extern "C" fn helper_map_new_default(
    ctx: *mut VmContext,
    default_val: i64,
    _b: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .alloc_map_with_default(Vec::new(), RedValue(default_val))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_map_clear(ctx: *mut VmContext, map: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.heap
        .map_clear(RedValue(map))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -8))
}

unsafe extern "C" fn helper_regex_quote(ctx: *mut VmContext, s_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(s) = e.heap.str_bytes(RedValue(s_raw)).map(|s| s.to_string()) else {
        return fail_actor(ctx, e, -4);
    };
    let quoted = ActorHeap::regex_quote(&s);
    e.heap
        .alloc_str(quoted)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_str_ljust(ctx: *mut VmContext, s_raw: i64, width_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let pad_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let Some(width) = RedValue(width_raw).as_int() else {
        return fail_actor(ctx, e, -4);
    };
    e.heap
        .str_ljust(RedValue(s_raw), width, RedValue(pad_raw))
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -4))
}

unsafe extern "C" fn helper_obj_ivar_defined(
    ctx: *mut VmContext,
    obj: i64,
    slot_or_field: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let defined = e
        .heap
        .obj_ivar_defined(RedValue(obj), RedValue(slot_or_field));
    RedValue::from_bool(defined).0
}

unsafe extern "C" fn helper_bit_shl(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    let lv = RedValue(lhs);
    let rv = RedValue(rhs);
    if let (Some(a), Some(b)) = (lv.as_int(), rv.as_int()) {
        let res = if b >= 0 {
            if b >= 63 {
                0
            } else {
                a.wrapping_shl(b as u32)
            }
        } else {
            let s = b.saturating_neg();
            if s >= 63 {
                if a < 0 { -1 } else { 0 }
            } else {
                a >> (s as u32)
            }
        };
        return RedValue::from_int(res).0;
    }
    e.heap
        .push_item(lv, rv)
        .map(|v| v.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -6))
}

unsafe extern "C" fn helper_bit_shr(ctx: *mut VmContext, lhs: i64, rhs: i64) -> i64 {
    let e = exec_ctx(ctx);
    let lv = RedValue(lhs);
    let rv = RedValue(rhs);
    let (Some(a), Some(b)) = (lv.as_int(), rv.as_int()) else {
        return fail_actor(ctx, e, -11);
    };
    let res = if b >= 0 {
        if b >= 63 {
            if a < 0 { -1 } else { 0 }
        } else {
            a >> (b as u32)
        }
    } else {
        let s = b.saturating_neg();
        if s >= 63 {
            0
        } else {
            a.wrapping_shl(s as u32)
        }
    };
    RedValue::from_int(res).0
}

unsafe extern "C" fn helper_map_entry_key(ctx: *mut VmContext, map: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -8);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .map_entry_key(RedValue(map), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

unsafe extern "C" fn helper_map_entry_val(ctx: *mut VmContext, map: i64, idx_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(idx) = RedValue(idx_raw).as_int() else {
        return fail_actor(ctx, e, -8);
    };
    if idx < 0 {
        return RED_NIL;
    }
    e.heap
        .map_entry_val(RedValue(map), idx as usize)
        .map(|rv| rv.0)
        .unwrap_or_else(|err| fail_heap_err(ctx, e, err, -8))
}

fn builtin_method_exists(class_name: &str, method: &str) -> bool {
    match method {
        "nil?" | "to_s" | "inspect" | "class" | "is_a?" | "kind_of?" | "instance_of?"
        | "respond_to?" => true,
        "freeze" => class_name == "String",
        "length" | "size" | "empty?" => {
            matches!(class_name, "String" | "Array" | "Hash" | "Range")
        }
        "push" => matches!(class_name, "String" | "Array"),
        "include?" => matches!(class_name, "String" | "Array" | "Hash" | "Range"),
        "cover?" | "begin" | "end" | "exclude_end?" | "min" | "max" => class_name == "Range",
        "to_a" | "first" | "last" => matches!(class_name, "Array" | "Range"),
        "split" | "strip" | "start_with?" | "end_with?" | "gsub" | "sub" | "scan" | "ljust" => {
            class_name == "String"
        }
        "match" | "match?" => matches!(class_name, "String" | "Regexp"),
        "source" => class_name == "Regexp",
        "join" => class_name == "Array",
        "to_i" | "to_f" => matches!(class_name, "Integer" | "Float" | "String"),
        "times" | "downto" => class_name == "Integer",
        "keys" | "values" | "delete" | "clear" | "has_key?" | "key?" => class_name == "Hash",
        "call" => class_name == "Proc",
        "each" => matches!(class_name, "Array" | "Hash" | "Range"),
        "map" | "select" | "reject" | "find" | "detect" | "any?" | "all?" | "each_with_index"
        | "reduce" | "inject" => matches!(class_name, "Array" | "Range"),
        _ => false,
    }
}

fn resolve_method_sym(heap: &ActorHeap, mname_raw: i64) -> Option<u32> {
    let rv = RedValue(mname_raw);
    if let Some(sym) = rv.as_symbol() {
        return Some(sym);
    }
    heap.str_bytes(rv).ok().map(intern_symbol)
}

unsafe extern "C" fn helper_dynamic_respond_to(
    ctx: *mut VmContext,
    recv: i64,
    mname_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let cls_sym = e.heap.ruby_class_sym(RedValue(recv));
    let Some(method_sym) = resolve_method_sym(&e.heap, mname_raw) else {
        return RED_FALSE;
    };
    if e.dispatch_snapshot.contains_key(&(cls_sym, method_sym)) {
        return RED_TRUE;
    }
    if let (Some(cls_name), Some(m_name)) = (symbol_name(cls_sym), symbol_name(method_sym)) {
        if builtin_method_exists(&cls_name, &m_name) {
            return RED_TRUE;
        }
    }
    RED_FALSE
}

unsafe extern "C" fn helper_dynamic_send(
    ctx: *mut VmContext,
    recv: i64,
    mname_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let block_v = e.arg_stack.pop().unwrap_or(RED_NIL);
    let kw_map = e.arg_stack.pop().unwrap_or(RED_NIL);
    let pos_arr = e.arg_stack.pop().unwrap_or(RED_NIL);

    let cls_sym = e.heap.ruby_class_sym(RedValue(recv));
    let method_sym = resolve_method_sym(&e.heap, mname_raw);

    let pos_rv = RedValue(pos_arr);
    let is_arr = matches!(e.heap.get(pos_rv), Some(HeapObject::Array(_)));
    let pos_len = if is_arr {
        e.heap.arr_len(pos_rv).unwrap_or(0)
    } else if pos_rv.is_nil() {
        0
    } else {
        1
    };
    let get_pos = |heap: &ActorHeap, idx: usize| -> i64 {
        if is_arr {
            heap.arr_get(pos_rv, idx as i64)
                .map(|r| r.0)
                .unwrap_or(RED_UNDEF)
        } else if idx == 0 && !pos_rv.is_nil() {
            pos_arr
        } else {
            RED_UNDEF
        }
    };

    // Proc#__send__(:call, *args)
    if matches!(e.heap.get(RedValue(recv)), Some(HeapObject::Closure { .. }))
        && method_sym.and_then(symbol_name).as_deref() == Some("call")
    {
        for i in (0..pos_len).rev() {
            let v = get_pos(&e.heap, i);
            if e.arg_stack.len() >= MAX_ARG_STACK {
                return fail_actor(ctx, e, -7);
            }
            e.arg_stack.push(v);
        }
        return helper_closure_call(ctx, recv, RedValue::from_int(pos_len as i64).0);
    }

    let target = method_sym.and_then(|ms| e.dispatch_snapshot.get(&(cls_sym, ms)).cloned());
    let Some(target) = target else {
        let cls_name = symbol_name(cls_sym).unwrap_or_else(|| "Object".to_string());
        let m_str = e.heap.val_to_string_lossy(RedValue(mname_raw));
        let msg = format!("NoMethodError: undefined method '{m_str}' for {cls_name}");
        if e.rescue_depth > 0 {
            if let Ok(s) = e.heap.alloc_str(&msg) {
                e.exception_pending = Some(s);
                return RED_UNDEF;
            }
        }
        return fail_actor_with_info(ctx, e, -20, "NoMethodError", msg);
    };

    if (target.slot as usize) >= e.system.max_slots {
        return fail_actor(ctx, e, -20);
    }
    let fn_addr = (*(*ctx).dispatch_base.add(target.slot as usize)).load(Ordering::Acquire);
    if fn_addr == 0 {
        return fail_actor(ctx, e, -20);
    }

    // Fast path: fixed positional args only, <= 1 param (zero heap allocation!)
    let a1 = if !target.has_rest && target.kw_param_syms.is_empty() && !target.has_kw_rest {
        let np = target.num_params as usize;
        if np == 0 {
            RED_NIL
        } else if np == 1 {
            if pos_len >= 1 {
                get_pos(&e.heap, 0)
            } else {
                RED_UNDEF
            }
        } else {
            for i in (1..np).rev() {
                let v = if i < pos_len {
                    get_pos(&e.heap, i)
                } else {
                    RED_UNDEF
                };
                if e.arg_stack.len() >= MAX_ARG_STACK {
                    return fail_actor(ctx, e, -7);
                }
                e.arg_stack.push(v);
            }
            if pos_len >= 1 {
                get_pos(&e.heap, 0)
            } else {
                RED_UNDEF
            }
        }
    } else {
        let np = target.num_params as usize;
        let mut all_params = Vec::with_capacity(
            np + usize::from(target.has_rest)
                + target.kw_param_syms.len()
                + usize::from(target.has_kw_rest),
        );
        for i in 0..np {
            all_params.push(if i < pos_len {
                get_pos(&e.heap, i)
            } else {
                RED_UNDEF
            });
        }
        if target.has_rest {
            let rest_rv = if is_arr {
                match e.heap.array_items_cloned(pos_rv) {
                    Ok(items) => {
                        let tail = if np < items.len() {
                            items[np..].to_vec()
                        } else {
                            Vec::new()
                        };
                        match e.heap.alloc_array(tail) {
                            Ok(r) => r,
                            Err(err) => return fail_heap_err(ctx, e, err, -6),
                        }
                    }
                    Err(err) => return fail_heap_err(ctx, e, err, -6),
                }
            } else {
                let mut v = Vec::new();
                if np == 0 && !pos_rv.is_nil() {
                    v.push(pos_rv);
                }
                match e.heap.alloc_array(v) {
                    Ok(r) => r,
                    Err(err) => return fail_heap_err(ctx, e, err, -6),
                }
            };
            all_params.push(rest_rv.0);
        }
        if !target.kw_param_syms.is_empty() || target.has_kw_rest {
            let km = if matches!(e.heap.get(RedValue(kw_map)), Some(HeapObject::Map(_))) {
                RedValue(kw_map)
            } else {
                match e.heap.alloc_map(Vec::new()) {
                    Ok(r) => r,
                    Err(err) => return fail_heap_err(ctx, e, err, -8),
                }
            };
            for &ksym in &target.kw_param_syms {
                let kr = RedValue::from_symbol(ksym);
                let val = if e.heap.map_has_key(km, kr).unwrap_or(false) {
                    e.heap.map_get(km, kr).map(|r| r.0).unwrap_or(RED_UNDEF)
                } else {
                    RED_UNDEF
                };
                all_params.push(val);
            }
            if target.has_kw_rest {
                if target.kw_param_syms.is_empty() {
                    all_params.push(km.0);
                } else {
                    let rest_m = match e.heap.alloc_map(Vec::new()) {
                        Ok(r) => r,
                        Err(err) => return fail_heap_err(ctx, e, err, -8),
                    };
                    let _ = e.heap.map_merge_into(rest_m, km);
                    for &ksym in &target.kw_param_syms {
                        let _ = e.heap.map_delete(rest_m, RedValue::from_symbol(ksym));
                    }
                    all_params.push(rest_m.0);
                }
            }
        }
        for &extra in all_params.iter().skip(1).rev() {
            if e.arg_stack.len() >= MAX_ARG_STACK {
                return fail_actor(ctx, e, -7);
            }
            e.arg_stack.push(extra);
        }
        all_params.first().copied().unwrap_or(RED_NIL)
    };

    if e.block_stack.len() >= MAX_BLOCK_STACK {
        return fail_actor(ctx, e, -7);
    }
    e.block_stack.push(block_v);
    let prev_slot = e.current_slot;
    let prev_line = e.current_line;
    e.call_stack.push((target.slot, 0));
    e.current_slot = target.slot;
    e.current_line = 0;

    let slot_fn: SlotFn = core::mem::transmute(fn_addr);
    let res = slot_fn(ctx, recv, a1);

    e.call_stack.pop();
    e.current_slot = prev_slot;
    e.current_line = prev_line;
    e.block_stack.pop();
    res
}

unsafe extern "C" fn helper_frame_push(ctx: *mut VmContext, slot_raw: i64, line_raw: i64) -> i64 {
    let e = exec_ctx(ctx);
    let slot_id = slot_raw.max(0) as u32;
    let line = line_raw.max(0) as u32;
    if e.call_stack.len() < 1024 {
        e.call_stack.push((slot_id, line));
    }
    e.current_slot = slot_id;
    e.current_line = line;
    RED_NIL
}

unsafe extern "C" fn helper_frame_pop(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.call_stack.pop();
    if let Some(&(s, l)) = e.call_stack.last() {
        e.current_slot = s;
        e.current_line = l;
    }
    RED_NIL
}

unsafe extern "C" fn helper_set_line(ctx: *mut VmContext, line_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let line = line_raw.max(0) as u32;
    e.current_line = line;
    if let Some(top) = e.call_stack.last_mut() {
        top.1 = line;
    }
    RED_NIL
}

unsafe extern "C" fn helper_recv_try(ctx: *mut VmContext, filter_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(filter) = ReceiveFilter::from_heap_val(&e.heap, filter_raw) else {
        return fail_actor(ctx, e, -3);
    };
    let actor_arc = e.system.actors.get(e.pid);
    let Some(arc) = actor_arc else {
        return RED_UNDEF;
    };
    let matched = {
        let mut actor = arc.lock().unwrap();
        let pos = actor
            .mailbox
            .iter()
            .position(|m| filter.matches(&m.payload));
        pos.and_then(|idx| actor.mailbox.remove(idx))
    };
    let Some(msg) = matched else {
        return RED_UNDEF;
    };
    e.system
        .metrics
        .messages_processed
        .fetch_add(1, Ordering::Relaxed);
    (*ctx).self_val = msg.from.0 as i64;
    match e.heap.attach(msg.payload) {
        Ok(rv) => rv.0,
        Err(_) => fail_actor(ctx, e, -2),
    }
}

unsafe extern "C" fn helper_coro_suspend(
    ctx: *mut VmContext,
    frame_raw: i64,
    filter_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let timeout_raw = e.arg_stack.pop().unwrap_or(RED_NIL);
    let timeout_rv = RedValue(timeout_raw);
    let timeout_ms = if timeout_rv.is_nil() {
        None
    } else if let Some(ms) = timeout_rv.as_int() {
        if ms <= 0 {
            return RED_FALSE;
        }
        Some(ms as u64)
    } else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    let Ok(filter) = ReceiveFilter::from_heap_val(&e.heap, filter_raw) else {
        let _ = fail_actor(ctx, e, -3);
        return RED_FALSE;
    };
    e.suspended = Some(SuspendRequest {
        frame: RedValue(frame_raw),
        filter,
        timeout_ms,
    });
    RED_TRUE
}

unsafe extern "C" fn helper_coro_take_frame(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    e.resume_frame.take().map_or(RED_NIL, |r| r.0)
}

unsafe extern "C" fn helper_monitor(ctx: *mut VmContext, target_pid: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Some(target) = decode_actor_id(target_pid) else {
        return fail_actor(ctx, e, -12);
    };
    let ok = e.system.monitor_structured(e.pid, target);
    RedValue::from_bool(ok).0
}

unsafe extern "C" fn helper_node_connect(ctx: *mut VmContext, addr_raw: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let Ok(addr) = e.heap.str_bytes(RedValue(addr_raw)) else {
        return fail_actor(ctx, e, -13);
    };
    match e.system.dist.connect_node_from_inner(addr) {
        Ok(name) => e
            .heap
            .alloc_str(name)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -2)),
        Err(_) => RED_NIL,
    }
}

unsafe extern "C" fn helper_whereis_remote(
    ctx: *mut VmContext,
    node_raw: i64,
    reg_raw: i64,
) -> i64 {
    let e = exec_ctx(ctx);
    let Some(node_name) = extract_nif_name(e, node_raw) else {
        return RED_NIL;
    };
    let Some(reg_name) = extract_nif_name(e, reg_raw) else {
        return RED_NIL;
    };
    let sym_id = intern_symbol(&reg_name);
    match e
        .system
        .dist
        .whereis_remote(&node_name, sym_id, Duration::from_secs(2))
    {
        Some(pid) => RedValue::from_pid(pid.0).0,
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_node_self(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    match e.system.dist.node_name() {
        Some(name) => e
            .heap
            .alloc_str(name)
            .map(|rv| rv.0)
            .unwrap_or_else(|_| fail_actor(ctx, e, -2)),
        None => RED_NIL,
    }
}

unsafe extern "C" fn helper_nodes(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let names = e.system.dist.connected_nodes();
    let mut vals = Vec::with_capacity(names.len());
    for n in names {
        match e.heap.alloc_str(n) {
            Ok(rv) => vals.push(rv),
            Err(_) => return fail_actor(ctx, e, -2),
        }
    }
    e.heap
        .alloc_array(vals)
        .map(|rv| rv.0)
        .unwrap_or_else(|_| fail_actor(ctx, e, -2))
}

pub(super) unsafe extern "C" fn actor_yield_trampoline(ctx: *mut VmContext, _a: i64, _b: i64) -> i64 {
    let e = exec_ctx(ctx);
    let sys = e.system;
    sys.metrics.preemptions.fetch_add(1, Ordering::Relaxed);

    let budget = sys.reductions_per_slice as i64;
    let remaining = (*ctx).reductions;
    let spent = budget.saturating_sub(remaining).max(1) as u64;
    e.used_reductions = e.used_reductions.saturating_add(spent);

    if e.killed.load(Ordering::Acquire) {
        e.crashed = Some(ExitReason::Killed);
        return 1;
    }
    if let Some(limit) = e.max_total_reductions {
        if e.used_reductions >= limit {
            e.crashed = Some(ExitReason::ReductionLimit);
            return 1;
        }
    }
    if e.crashed.is_some() {
        return 1;
    }

    (*ctx).reductions = budget;

    if e.yield_depth < MAX_PREEMPT_YIELD_DEPTH {
        let next_pid = WORKER_IDX
            .with(|c| c.get())
            .and_then(|my_idx| sys.run_queues.try_pop(my_idx));
        if let Some(pid) = next_pid {
            sys.execute_one_turn(pid, e.yield_depth + 1);
        }
        thread::yield_now();
    }

    0
}


pub(super) fn actor_helpers() -> [SlotFn; 136] {
    [
        helper_self_pid,
        helper_send,
        helper_spawn,
        helper_heap_alloc,
        helper_heap_load,
        helper_heap_store,
        helper_crash,
        helper_mri_to_zend,
        helper_zend_to_mri,
        helper_send,
        helper_str_from_sym,
        helper_str_concat,
        helper_str_push,
        helper_str_len,
        helper_str_freeze,
        helper_arr_new,
        helper_arr_push,
        helper_arr_get,
        helper_push_arg,
        helper_arr_set,
        helper_arr_len,
        helper_map_new,
        helper_map_get,
        helper_map_set,
        helper_map_len,
        helper_obj_new,
        helper_obj_get_field,
        helper_obj_set_field,
        helper_val_eq,
        helper_type_of,
        helper_php_truthy,
        helper_php_add,
        helper_send_after,
        helper_tcp_write,
        helper_tcp_close,
        helper_tcp_listen,
        helper_tcp_local_port,
        helper_puts,
        helper_to_str,
        helper_str_contains,
        helper_len,
        helper_push,
        helper_index_get,
        helper_index_set,
        helper_int_div,
        helper_int_mod,
        helper_nif_call_sync,
        helper_nif_call_async,
        helper_register,
        helper_whereis,
        helper_spawn_supervised,
        helper_tcp_connect,
        helper_float_from_bits,
        helper_ruby_add,
        helper_ruby_sub,
        helper_ruby_mul,
        helper_ruby_div,
        helper_ruby_lt,
        helper_pop_arg,
        helper_obj_class,
        helper_raise,
        helper_rescue_enter,
        helper_rescue_exit,
        helper_take_exc,
        helper_has_exc,
        helper_str_split,
        helper_str_strip,
        helper_arr_join,
        helper_str_starts_with,
        helper_str_ends_with,
        helper_str_replace,
        helper_to_i,
        helper_to_f,
        helper_map_keys,
        helper_map_values,
        helper_map_delete,
        helper_empty,
        helper_has_key,
        helper_link,
        helper_trap_exit,
        helper_port_call,
        helper_port_call_async,
        helper_tls_listen,
        helper_closure_new,
        helper_closure_env_get,
        helper_closure_call,
        helper_block_push,
        helper_block_pop,
        helper_block_current,
        helper_recv_try,
        helper_coro_suspend,
        helper_coro_take_frame,
        helper_monitor,
        helper_node_connect,
        helper_whereis_remote,
        helper_node_self,
        helper_nodes,
        helper_obj_new_sized,
        helper_obj_get_slot,
        helper_obj_set_slot,
        helper_ruby_class,
        helper_is_a,
        helper_range_new,
        helper_range_new_excl,
        helper_range_to_a,
        helper_include,
        helper_range_bounds,
        helper_regex_new,
        helper_regex_match_index,
        helper_regex_match,
        helper_regex_match_bool,
        helper_regex_scan,
        helper_regex_sub,
        helper_regex_gsub,
        helper_regex_source,
        helper_arg_count,
        helper_push_args_array,
        helper_map_merge,
        helper_arr_extend,
        helper_arr_slice,
        helper_http_parse_stream,
        helper_http_parse_request,
        helper_map_new_default,
        helper_map_clear,
        helper_regex_quote,
        helper_str_ljust,
        helper_obj_ivar_defined,
        helper_bit_shl,
        helper_bit_shr,
        helper_map_entry_key,
        helper_map_entry_val,
        helper_dynamic_send,
        helper_dynamic_respond_to,
        helper_frame_push,
        helper_frame_pop,
        helper_set_line,
    ]
}
