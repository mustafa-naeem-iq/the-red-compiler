use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use red_compiler::{
    intern_symbol, ActorHeap, ActorId, ActorStatus, ActorSystem, CoatQuality, DetachedValue,
    ExitReason, HeapError, IrBuilder, RedValue, SlotKey, ACTOR_HELPER_ARR_GET,
    ACTOR_HELPER_ARR_LEN, ACTOR_HELPER_ARR_NEW, ACTOR_HELPER_ARR_PUSH, ACTOR_HELPER_CRASH,
    ACTOR_HELPER_MAP_GET, ACTOR_HELPER_MAP_NEW, ACTOR_HELPER_MAP_SET, ACTOR_HELPER_OBJ_GET_FIELD,
    ACTOR_HELPER_OBJ_NEW, ACTOR_HELPER_OBJ_SET_FIELD, ACTOR_HELPER_PHP_ADD,
    ACTOR_HELPER_PHP_TRUTHY, ACTOR_HELPER_PUSH_ARG, ACTOR_HELPER_SEND, ACTOR_HELPER_STR_FREEZE,
    ACTOR_HELPER_STR_FROM_SYM, ACTOR_HELPER_STR_PUSH, ACTOR_HELPER_TYPE_OF, ACTOR_HELPER_VAL_EQ,
    RED_FALSE, RED_NIL, RED_TRUE, RED_TYPE_ARRAY, RED_TYPE_FROZEN_BIN, RED_TYPE_MAP,
    RED_TYPE_OBJECT, RED_TYPE_STR,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_actor_val_{}_{}_{}.red.dust",
            name,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&p);
        Self(p)
    }
}

impl Drop for TempSlab {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn c_sym(b: &mut IrBuilder, sym_id: u32) -> red_compiler::VReg {
    b.const_i64(RedValue::from_symbol(sym_id).0)
}

#[test]
fn redvalue_bit_tags_and_ruby_truthiness() {
    let i0 = RedValue::from_int(0);
    let i_neg = RedValue::from_int(-42);
    let sym = RedValue::from_symbol(intern_symbol("orders"));
    let pid = RedValue::from_pid(1234);
    let h = RedValue::from_heap_handle(7);

    assert_eq!(i0.as_int(), Some(0));
    assert_eq!(i_neg.as_int(), Some(-42));
    assert_eq!(sym.as_symbol(), Some(intern_symbol("orders")));
    assert_eq!(pid.as_pid(), Some(1234));
    assert_eq!(h.as_heap_handle(), Some(7));

    assert!(!RedValue(RED_FALSE).is_ruby_truthy());
    assert!(!RedValue(RED_NIL).is_ruby_truthy());
    assert!(RedValue(RED_TRUE).is_ruby_truthy());
    assert!(i0.is_ruby_truthy());
    assert!(h.is_ruby_truthy());
    assert!(sym.is_ruby_truthy());
    assert!(pid.is_ruby_truthy());
}

#[test]
fn actor_private_mutable_oop_object_array_map_string() {
    let tmp = TempSlab::new("oop_heap");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let cls_order = intern_symbol("Order");
    let fld_count = intern_symbol("@count");
    let fld_echo = intern_symbol("@echo");
    let fld_items = intern_symbol("@items");
    let fld_meta = intern_symbol("@meta");
    let sym_hi = intern_symbol("hi");
    let sym_bang = intern_symbol("!");
    let sym_key = intern_symbol("tag");

    let mut b = IrBuilder::new();
    let _state = b.param(0);
    let msg = b.param(1);
    let zero = b.const_i64(0);

    let v_cls = c_sym(&mut b, cls_order);
    let obj = b.call_helper(ACTOR_HELPER_OBJ_NEW, v_cls, zero);

    let v_fld_count = c_sym(&mut b, fld_count);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, msg, zero);
    let _ = b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, obj, v_fld_count);

    // Verify OBJ_GET_FIELD reads back exact @count and stores in @echo.
    let got_count = b.call_helper(ACTOR_HELPER_OBJ_GET_FIELD, obj, v_fld_count);
    let v_fld_echo = c_sym(&mut b, fld_echo);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, got_count, zero);
    let _ = b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, obj, v_fld_echo);

    let arr = b.call_helper(ACTOR_HELPER_ARR_NEW, zero, zero);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, msg);
    let v_fld_items = c_sym(&mut b, fld_items);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, arr, zero);
    let _ = b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, obj, v_fld_items);

    let v_hi = c_sym(&mut b, sym_hi);
    let s = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_hi, zero);
    let v_bang = c_sym(&mut b, sym_bang);
    let suffix = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_bang, zero);
    let s_mut = b.call_helper(ACTOR_HELPER_STR_PUSH, s, suffix);

    let map = b.call_helper(ACTOR_HELPER_MAP_NEW, zero, zero);
    let v_key = c_sym(&mut b, sym_key);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, s_mut, zero);
    let _ = b.call_helper(ACTOR_HELPER_MAP_SET, map, v_key);

    let v_fld_meta = c_sym(&mut b, fld_meta);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, map, zero);
    let _ = b.call_helper(ACTOR_HELPER_OBJ_SET_FIELD, obj, v_fld_meta);
    b.ret(obj);

    let k1 = SlotKey::from_parts("actor:oop", b"oop", 1);
    sys.paint_actor_ir(1, k1, CoatQuality::Sealed, &b.build().unwrap())
        .expect("paint");

    let pid = sys.spawn(1, RED_NIL);
    assert!(sys.send(ActorId(0), pid, RedValue::from_int(77).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    let detached = sys.actor_detached_state(pid).expect("detached state");
    assert_eq!(
        detached,
        DetachedValue::Object {
            class_id: cls_order,
            fields: vec![
                (fld_count, DetachedValue::Imm(RedValue::from_int(77).0)),
                (fld_echo, DetachedValue::Imm(RedValue::from_int(77).0)),
                (
                    fld_items,
                    DetachedValue::Array(vec![DetachedValue::Imm(RedValue::from_int(77).0)])
                ),
                (
                    fld_meta,
                    DetachedValue::Map(vec![(
                        DetachedValue::Imm(RedValue::from_symbol(sym_key).0),
                        DetachedValue::Str("hi!".to_string())
                    )])
                ),
            ]
        }
    );
}

#[test]
fn actor_mailbox_deep_copy_isolation_prevents_cross_actor_mutation() {
    let tmp = TempSlab::new("deep_copy");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let mut br = IrBuilder::new();
    let _st = br.param(0);
    let msg = br.param(1);
    br.ret(msg);
    sys.paint_actor_ir(
        2,
        SlotKey::from_parts("actor:recv", b"r", 1),
        CoatQuality::Sealed,
        &br.build().unwrap(),
    )
    .expect("paint recv");
    let receiver = sys.spawn(2, RED_NIL);

    let sym_base = intern_symbol("base");
    let sym_extra = intern_symbol("_mutated_by_sender");

    let mut bs = IrBuilder::new();
    let _st = bs.param(0);
    let _m = bs.param(1);
    let zero = bs.const_i64(0);
    let v_base = c_sym(&mut bs, sym_base);
    let s = bs.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_base, zero);
    let arr = bs.call_helper(ACTOR_HELPER_ARR_NEW, zero, zero);
    let _ = bs.call_helper(ACTOR_HELPER_ARR_PUSH, arr, s);

    let recv_pid = bs.const_i64(receiver.0 as i64);
    let _ = bs.call_helper(ACTOR_HELPER_SEND, recv_pid, arr);

    let v_extra = c_sym(&mut bs, sym_extra);
    let extra = bs.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_extra, zero);
    let _ = bs.call_helper(ACTOR_HELPER_STR_PUSH, s, extra);
    let n99 = bs.const_i64(RedValue::from_int(99).0);
    let _ = bs.call_helper(ACTOR_HELPER_ARR_PUSH, arr, n99);
    bs.ret(arr);

    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("actor:sender", b"s", 1),
        CoatQuality::Sealed,
        &bs.build().unwrap(),
    )
    .expect("paint sender");
    let sender = sys.spawn(1, RED_NIL);

    assert!(sys.send(ActorId(0), sender, RedValue::from_int(1).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    assert_eq!(
        sys.actor_detached_state(sender),
        Some(DetachedValue::Array(vec![
            DetachedValue::Str("base_mutated_by_sender".to_string()),
            DetachedValue::Imm(RedValue::from_int(99).0),
        ]))
    );
    assert_eq!(
        sys.actor_detached_state(receiver),
        Some(DetachedValue::Array(vec![DetachedValue::Str(
            "base".to_string()
        )]))
    );
}

#[test]
fn actor_frozen_bin_zero_copy_arc_and_immutability_crash_guard() {
    let tmp = TempSlab::new("frozen_bin");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let mut b_safe = IrBuilder::new();
    let _st = b_safe.param(0);
    let msg = b_safe.param(1);
    let zero = b_safe.const_i64(0);
    let frozen = b_safe.call_helper(ACTOR_HELPER_STR_FREEZE, msg, zero);
    b_safe.ret(frozen);
    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("actor:safe_bin", b"sb", 1),
        CoatQuality::Sealed,
        &b_safe.build().unwrap(),
    )
    .expect("paint safe");

    let mut b_bad = IrBuilder::new();
    let _st = b_bad.param(0);
    let msg2 = b_bad.param(1);
    let _ = b_bad.call_helper(ACTOR_HELPER_STR_PUSH, msg2, msg2);
    b_bad.ret(msg2);
    sys.paint_actor_ir(
        2,
        SlotKey::from_parts("actor:bad_bin", b"bb", 1),
        CoatQuality::Sealed,
        &b_bad.build().unwrap(),
    )
    .expect("paint bad");

    let safe_a = sys.spawn(1, RED_NIL);
    let safe_b = sys.spawn(1, RED_NIL);
    let bad = sys.spawn(2, RED_NIL);

    let big_bytes: Arc<[u8]> = Arc::from(vec![b'R'; 128 * 1024].into_boxed_slice());
    assert!(sys.send_detached(
        ActorId(0),
        safe_a,
        DetachedValue::FrozenBin(Arc::clone(&big_bytes))
    ));
    assert!(sys.send_detached(
        ActorId(0),
        safe_b,
        DetachedValue::FrozenBin(Arc::clone(&big_bytes))
    ));
    assert!(sys.send_detached(
        ActorId(0),
        bad,
        DetachedValue::FrozenBin(Arc::clone(&big_bytes))
    ));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    match (
        sys.actor_detached_state(safe_a),
        sys.actor_detached_state(safe_b),
    ) {
        (Some(DetachedValue::FrozenBin(aa)), Some(DetachedValue::FrozenBin(bb))) => {
            assert!(Arc::ptr_eq(&aa, &big_bytes));
            assert!(Arc::ptr_eq(&aa, &bb));
        }
        other => panic!("expected FrozenBin pair, got {other:?}"),
    }

    assert!(matches!(
        sys.actor_status(bad),
        Some(ActorStatus::Dead(ExitReason::Crashed(-5)))
    ));
    assert_eq!(sys.actor_heap_object_count(bad), Some(0));
}

#[test]
fn actor_crash_drops_rich_heap_and_supervisor_restarts_cleanly() {
    let tmp = TempSlab::new("sup_rich_heap");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let sym_hello = intern_symbol("hello_leak_free");

    let mut b = IrBuilder::new();
    let _st = b.param(0);
    let msg = b.param(1);
    let zero_fix = b.const_i64(RedValue::from_int(0).0);
    let zero = b.const_i64(0);
    let l_crash = b.new_label();
    let l_ok = b.new_label();
    b.branch_lt(msg, zero_fix, l_crash, l_ok);

    b.bind_label(l_crash);
    let code = b.const_i64(-77);
    let d = b.call_helper(ACTOR_HELPER_CRASH, code, zero);
    b.ret(d);

    b.bind_label(l_ok);
    let v_hello = c_sym(&mut b, sym_hello);
    let s = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_hello, zero);
    let arr = b.call_helper(ACTOR_HELPER_ARR_NEW, zero, zero);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, s);
    b.ret(arr);

    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("actor:sup_rich", b"sr", 1),
        CoatQuality::Sealed,
        &b.build().unwrap(),
    )
    .expect("paint");

    let worker = sys.spawn_supervised(1, RED_NIL, 1);
    assert!(sys.send(ActorId(0), worker, RedValue::from_int(1).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.actor_heap_object_count(worker), Some(2));

    assert!(sys.send(ActorId(0), worker, RedValue::from_int(-1).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.metrics().supervisor_restarts, 1);
    assert_eq!(sys.actor_heap_object_count(worker), Some(0));
    assert_eq!(sys.actor_status(worker), Some(ActorStatus::Waiting));

    assert!(sys.send(ActorId(0), worker, RedValue::from_int(2).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(sys.actor_heap_object_count(worker), Some(2));
}

#[test]
fn actor_divergent_ruby_vs_php_rich_value_physics_on_same_heap() {
    let mut heap = ActorHeap::new();
    let empty_str = heap.alloc_str("").unwrap();
    let zero_str = heap.alloc_str("0").unwrap();
    let str_15 = heap.alloc_str("15").unwrap();
    let empty_arr = heap.alloc_array(Vec::new()).unwrap();

    assert!(empty_str.is_ruby_truthy());
    assert!(zero_str.is_ruby_truthy());
    assert!(empty_arr.is_ruby_truthy());
    assert!(!heap.php_is_truthy(empty_str));
    assert!(!heap.php_is_truthy(zero_str));
    assert!(!heap.php_is_truthy(empty_arr));
    assert_eq!(
        heap.php_add(str_15, RedValue::from_int(5)).unwrap(),
        RedValue::from_int(20)
    );
    let imm_err = heap
        .str_freeze(empty_str)
        .and_then(|f| heap.str_push(f, zero_str))
        .unwrap_err();
    assert_eq!(imm_err, HeapError::ImmutableObject);

    let tmp = TempSlab::new("poly_rich");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 1000).expect("open");

    let sym_zero = intern_symbol("0");
    let sym_fifteen = intern_symbol("15");

    let mut b = IrBuilder::new();
    let _st = b.param(0);
    let _m = b.param(1);
    let zero = b.const_i64(0);
    let v_zero = c_sym(&mut b, sym_zero);
    let v_fifteen = c_sym(&mut b, sym_fifteen);
    let v_five = b.const_i64(RedValue::from_int(5).0);
    let v_idx0 = b.const_i64(RedValue::from_int(0).0);
    let v_42 = b.const_i64(RedValue::from_int(42).0);

    let s0 = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_zero, zero);
    let s15 = b.call_helper(ACTOR_HELPER_STR_FROM_SYM, v_fifteen, zero);
    let arr = b.call_helper(ACTOR_HELPER_ARR_NEW, zero, zero);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, s0);

    let t_str = b.call_helper(ACTOR_HELPER_TYPE_OF, s0, zero);
    let t_arr = b.call_helper(ACTOR_HELPER_TYPE_OF, arr, zero);
    let php_t0 = b.call_helper(ACTOR_HELPER_PHP_TRUTHY, s0, zero);
    let php_sum = b.call_helper(ACTOR_HELPER_PHP_ADD, s15, v_five);
    let arr_len = b.call_helper(ACTOR_HELPER_ARR_LEN, arr, zero);
    let elem0 = b.call_helper(ACTOR_HELPER_ARR_GET, arr, v_idx0);
    let same = b.call_helper(ACTOR_HELPER_VAL_EQ, elem0, s0);

    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, t_str);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, t_arr);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, php_t0);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, php_sum);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, arr_len);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, same);

    let map = b.call_helper(ACTOR_HELPER_MAP_NEW, zero, zero);
    let _ = b.call_helper(ACTOR_HELPER_PUSH_ARG, v_42, zero);
    let _ = b.call_helper(ACTOR_HELPER_MAP_SET, map, s15);
    let got_map = b.call_helper(ACTOR_HELPER_MAP_GET, map, s15);
    let t_map = b.call_helper(ACTOR_HELPER_TYPE_OF, map, zero);
    let frozen = b.call_helper(ACTOR_HELPER_STR_FREEZE, s0, zero);
    let t_froz = b.call_helper(ACTOR_HELPER_TYPE_OF, frozen, zero);
    let obj = b.call_helper(ACTOR_HELPER_OBJ_NEW, zero, zero);
    let t_obj = b.call_helper(ACTOR_HELPER_TYPE_OF, obj, zero);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, got_map);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, t_map);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, t_froz);
    let _ = b.call_helper(ACTOR_HELPER_ARR_PUSH, arr, t_obj);
    b.ret(arr);

    sys.paint_actor_ir(
        1,
        SlotKey::from_parts("actor:poly_rich", b"pr", 1),
        CoatQuality::Sealed,
        &b.build().unwrap(),
    )
    .expect("paint");

    let pid = sys.spawn(1, RED_NIL);
    assert!(sys.send(ActorId(0), pid, RedValue::from_int(1).0));
    assert!(sys.wait_idle(Duration::from_secs(2)));

    assert_eq!(
        sys.actor_detached_state(pid),
        Some(DetachedValue::Array(vec![
            DetachedValue::FrozenBin(Arc::from(b"0".to_vec().into_boxed_slice())),
            DetachedValue::Imm(RedValue::from_int(RED_TYPE_STR).0),
            DetachedValue::Imm(RedValue::from_int(RED_TYPE_ARRAY).0),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RedValue::from_int(20).0),
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RedValue::from_int(42).0),
            DetachedValue::Imm(RedValue::from_int(RED_TYPE_MAP).0),
            DetachedValue::Imm(RedValue::from_int(RED_TYPE_FROZEN_BIN).0),
            DetachedValue::Imm(RedValue::from_int(RED_TYPE_OBJECT).0),
        ]))
    );
}

#[test]
fn test_per_actor_gc_reclaims_transient_garbage_and_preserves_cyclic_state() {
    let tmp = TempSlab::new("per_actor_gc");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 2, 2000).expect("open");

    // Verify cyclic/aliased references survive Cheney GC directly at the heap level.
    {
        let mut h = red_compiler::value::ActorHeap::new();
        let arr_a = h.alloc_array(Vec::new()).unwrap();
        let arr_b = h.alloc_array(vec![arr_a]).unwrap();
        h.arr_push(arr_a, arr_b).unwrap();
        let keep_str = h.alloc_str("alive").unwrap();
        h.arr_push(arr_a, keep_str).unwrap();
        // Allocate 200 unreachable garbage strings before collecting.
        for i in 0..200 {
            let _ = h.alloc_str(format!("garbage_{i}")).unwrap();
        }
        assert_eq!(h.object_count(), 203);
        let (new_root, reclaimed) = h.collect_garbage(arr_a);
        assert_eq!(reclaimed, 200);
        assert_eq!(h.object_count(), 3);
        // Check cycle integrity: new_root[0][0] points to new_root, new_root[1] == "alive".
        let child_b = h.arr_get(new_root, 0).unwrap();
        assert_eq!(h.arr_get(child_b, 0).unwrap(), new_root);
        let alive = h.arr_get(new_root, 1).unwrap();
        assert_eq!(h.format_value(alive), "alive");
    }

    // Actor run 5,000 turns allocating transient strings + arrays while retaining a Map counter.
    let pid2_src = r#"
class Box
  def initialize(n)
    @n = n
  end
end

def worker(state, msg)
  cur = if state.nil?
    0
  else
    state[:count]
  end
  tmp1 = "garbage_a_" + msg.to_s
  tmp2 = "garbage_b_" + msg.to_s
  tmp_arr = [tmp1, tmp2, "garbage_c"]
  b = Box.new(tmp_arr.length + msg)
  { count: cur + 1, last: b }
end
"#;
    let sym_cnt = DetachedValue::Imm(RedValue::from_symbol(intern_symbol("count")).0);
    let prog2 =
        red_compiler::load_ruby_program(&sys, pid2_src, CoatQuality::Sealed).expect("load2");
    let w2 = prog2.slot_names.iter().position(|n| n == "worker").unwrap() as u32;
    let p2 = sys.spawn(w2, RED_NIL);

    for i in 0..5_000i64 {
        assert!(sys.send(ActorId(0), p2, RedValue::from_int(i).0));
    }
    assert!(sys.wait_idle(Duration::from_secs(5)));

    assert_eq!(sys.actor_status(p2), Some(ActorStatus::Waiting));
    let obj_count = sys.actor_heap_object_count(p2).expect("obj count");
    assert!(
        obj_count <= 128,
        "expected bounded heap <= 128, got {obj_count}"
    );

    let m = sys.metrics();
    assert!(m.gc_collections > 0, "expected gc_collections > 0");
    assert!(
        m.gc_objects_reclaimed > 10_000,
        "expected > 10,000 reclaimed objects, got {}",
        m.gc_objects_reclaimed
    );

    let DetachedValue::Map(final_map) = sys.actor_detached_state(p2).unwrap() else {
        panic!("expected Map state");
    };
    let final_cnt = final_map
        .iter()
        .find(|(k, _)| *k == sym_cnt)
        .map(|(_, v)| v.clone());
    assert_eq!(
        final_cnt,
        Some(DetachedValue::Imm(RedValue::from_int(5_000).0))
    );
}
