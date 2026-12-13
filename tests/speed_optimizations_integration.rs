use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use red_compiler::codegen::{compile_aarch64, compile_x86_64};
use red_compiler::value::{intern_shape, shape_fields, ActorHeap, HeapObject, RED_TYPE_FLOAT};
use red_compiler::{
    load_ruby_program, run_ruby_main, ActorId, ActorStatus, ActorSystem, CoatQuality, CodeKvEngine,
    DetachedValue, ExitReason, HeapError, IrBuilder, PaintOutcome, RedValue, SlotKey, RED_FALSE,
    RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_spd_{}_{}_{}", name, std::process::id(), id));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn test_flonum_bit_codec_fallback_gc_mailbox_and_json_sqlite() {
    // Bit-exact immediate Flonum roundtrip for normal floats & +/-0.0
    let exact_cases = [
        0.0f64,
        -0.0f64,
        1.0,
        -1.0,
        1.5,
        -3.141_592_653_589_793,
        1e-37,
        1e37,
        0.125,
    ];
    for &f in &exact_cases {
        let rv = RedValue::from_flonum(f).expect("expected immediate flonum");
        assert!(rv.is_flonum());
        assert!(!rv.is_heap_handle());
        assert!(rv.is_ruby_truthy(), "Ruby 0.0 and all floats are truthy");
        let rt = rv.as_flonum().expect("unpack");
        assert_eq!(rt.to_bits(), f.to_bits(), "bit mismatch for {f}");
    }

    // Out-of-range, subnormal, Inf, and NaN fall back to heap floats cleanly.
    let heap_cases = [
        1e300f64,
        1e-300f64,
        f64::MIN_POSITIVE / 4.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    let mut heap = ActorHeap::new();
    for &f in &heap_cases {
        assert!(RedValue::from_flonum(f).is_none());
        let hv = heap.alloc_float(f).expect("alloc heap float");
        assert!(hv.is_heap_handle());
        assert_eq!(heap.type_of(hv), RED_TYPE_FLOAT);
    }

    // Immediate equality semantics: 0.0 == -0.0, 1 == 1.0, NaN != NaN
    let pzero = heap.alloc_float(0.0).unwrap();
    let nzero = heap.alloc_float(-0.0).unwrap();
    let flt_one = heap.alloc_float(1.0).unwrap();
    let nan = heap.alloc_float(f64::NAN).unwrap();
    assert_eq!(heap.type_of(pzero), RED_TYPE_FLOAT);
    assert!(!heap.php_is_truthy(pzero));
    assert!(heap.php_is_truthy(flt_one));
    assert!(heap.values_equal(pzero, nzero));
    assert!(heap.values_equal(RedValue::from_int(1), flt_one));
    assert!(heap.values_equal(flt_one, RedValue::from_int(1)));
    assert!(!heap.values_equal(nan, nan));

    // GC survival + end-to-end Ruby 120k float loop (previously crashed at 65,536 heap objects!),
    // mailbox transfer of Flonums, JSON serialization, and SQLite NIF.
    let dir = TempDir::new("flonum_e2e");
    let slab = dir.0.join("flonum.red.dust");
    let db_path = dir.0.join("flonum.sqlite3");
    let db_str = db_path.to_string_lossy().replace('\\', "\\\\");

    let src = format!(
        r#"
def echo_float_worker(state, msg)
  if msg == nil
    return state
  end
  caller = msg[0]
  val = msg[1]
  send(caller, val * 2.0 - 0.5)
  val
end

def heavy_float_loop(n)
  i = 0
  acc = 0.0
  while i < n
    acc = acc + 0.5 - (-0.25)
    acc = acc / 2.0 + 1.0
    i += 1
  end
  acc
end

def main(state, msg)
  w = spawn(:echo_float_worker, 0.0)
  send(w, [self_pid, 3.25])
  reply = receive()

  loop_val = heavy_float_loop(120_000)
  truthy_zero = if 0.0
    true
  else
    false
  end
  neg_zero_eq = (0.0 == -0.0)
  int_flt_eq = (1 == 1.0)
  big = "1.0e200".to_f * "1.0e150".to_f

  j = JSON.generate({{ f: reply, z: -0.0, big_inf: (big > 1000.0) }})
  parsed = JSON.parse(j)

  db = nif_call("sqlite_open", ["{db_str}"])
  nif_call("sqlite_exec", [db, "CREATE TABLE nums (v REAL);"])
  nif_call("sqlite_exec", [db, "INSERT INTO nums (v) VALUES (" + reply.to_s + ");"])
  rows = nif_call("sqlite_query", [db, "SELECT v FROM nums;"])
  nif_call("sqlite_close", [db])

  [reply, loop_val, truthy_zero, neg_zero_eq, int_flt_eq, parsed["f"], rows[0]["v"]]
end
"#
    );

    let sys = ActorSystem::open(&slab, 64, 2 * 1024 * 1024, 2, 2000).expect("open");
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(items[0], DetachedValue::Float(6.0));
    let DetachedValue::Float(loop_f) = items[1] else {
        panic!("expected float loop_val, got {:?}", items[1]);
    };
    assert!(
        (loop_f - 2.75).abs() < 1e-12,
        "expected convergent loop_val ~2.75, got {loop_f}"
    );
    assert_eq!(items[2], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[3], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[4], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[5], DetachedValue::Float(6.0));
    assert_eq!(items[6], DetachedValue::Float(6.0));
}

#[test]
fn test_red_map_indexed_lookup_order_delete_float_key_and_gc() {
    // Heap-level test: insert 1,500 keys, verify 1 == 1.0 hash consistency, delete & GC compaction.
    let mut heap = ActorHeap::new();
    let map = heap.alloc_map(Vec::new()).expect("alloc map");
    for i in 0..1500i64 {
        let k = if i % 5 == 0 {
            heap.alloc_str(format!("k_{i}")).unwrap()
        } else {
            RedValue::from_int(i)
        };
        heap.map_set(map, k, RedValue::from_int(i * 10 + 1))
            .unwrap();
    }
    assert_eq!(heap.map_len(map).unwrap(), 1500);

    // 1.0 matches integer key 1 cleanly
    let flt_one = heap.alloc_float(1.0).unwrap();
    assert_eq!(heap.map_get(map, flt_one).unwrap(), RedValue::from_int(11));
    assert!(heap.map_has_key(map, flt_one).unwrap());

    // Delete preserves insertion order and updates index cleanly
    let k10 = heap.alloc_str("k_10").unwrap();
    assert_eq!(heap.map_delete(map, k10).unwrap(), RedValue::from_int(101));
    assert_eq!(heap.map_len(map).unwrap(), 1499);
    assert!(!heap.map_has_key(map, RedValue::from_int(10)).is_err());

    // Verify Cheney GC compaction preserves all 1,499 keys & allows subsequent indexed lookups.
    let garbage = heap.alloc_str("dead_garbage").unwrap();
    assert_ne!(garbage, RedValue::nil());
    let (remapped_map, reclaimed) = heap.collect_garbage(map);
    assert!(reclaimed >= 1);
    assert_eq!(heap.map_len(remapped_map).unwrap(), 1499);
    let k25 = heap.alloc_str("k_25").unwrap();
    assert_eq!(
        heap.map_get(remapped_map, k25).unwrap(),
        RedValue::from_int(251)
    );
    assert_eq!(
        heap.map_get(remapped_map, RedValue::from_int(999)).unwrap(),
        RedValue::from_int(9991)
    );

    // End-to-end Ruby test verifying insertion order on `.keys` / `.values`, delete, and 1==1.0
    let dir = TempDir::new("redmap");
    let slab = dir.0.join("redmap.red.dust");
    let src = r#"
h = {}
i = 0
while i < 1500
  h[i] = i + 100
  i += 1
end
h[1] = 777
hit_flt = h[1.0]
h.delete(0)
h.delete(500)
ks = h.keys
vs = h.values
[h.length, hit_flt, ks[0], ks[1], ks[1497], vs[0], h.has_key?(500), h.has_key?(1499)]
"#;
    let sys = ActorSystem::open(&slab, 64, 2 * 1024 * 1024, 1, 2000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(1498).0),
            DetachedValue::Imm(RedValue::from_int(777).0),
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Imm(RedValue::from_int(1499).0),
            DetachedValue::Imm(RedValue::from_int(777).0),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
        ])
    );
}

#[test]
fn test_dense_object_slots_inheritance_mixins_gc_json_and_mailbox() {
    let s1 = intern_shape(&[10, 20]);
    let s2 = intern_shape(&[10, 20]);
    assert_eq!(s1, s2);
    assert_eq!(&*shape_fields(s1), &[10, 20]);

    let dir = TempDir::new("dense_slots");
    let slab = dir.0.join("dense.red.dust");
    let src = r#"
module Taggable
  def set_tag(t)
    @tag = t
  end
  def tag
    @tag
  end
end

class BaseModel
  def initialize(id)
    @id = id
  end
  def id
    @id
  end
  def unset_val
    @never_assigned
  end
end

class OrderItem < BaseModel
  include Taggable

  def initialize(id, qty, price)
    @id = id
    @qty = qty
    @price = price
  end

  def bump(delta)
    @qty += delta
    @qty * @price + @id
  end
end

def receiver_worker(state, msg)
  if msg == nil
    return state
  end
  caller = msg[0]
  item = msg[1]
  send(caller, [item.id, item.bump(3), item.tag])
  item
end

def main(state, msg)
  item = OrderItem.new(5, 2, 10)
  item.set_tag("vip")
  u = item.unset_val
  sum1 = item.bump(1) # (2+1)*10 + 5 = 35
  w = spawn(:receiver_worker, nil)
  send(w, [self_pid, item])
  rem_res = receive()
  [u, sum1, rem_res, item.bump(0)]
end
"#;
    let sys = ActorSystem::open(&slab, 64, 2 * 1024 * 1024, 2, 2000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RED_NIL),
            DetachedValue::Imm(RedValue::from_int(35).0),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(5).0),
                DetachedValue::Imm(RedValue::from_int(65).0), // isolated copy: (3+3)*10+5
                DetachedValue::Str("vip".into()),
            ]),
            DetachedValue::Imm(RedValue::from_int(35).0), // caller's @qty remains 3
        ])
    );

    // Direct heap test: verify OutOfBounds on invalid slot index
    let mut heap = ActorHeap::new();
    let obj = heap.alloc_object_with_shape(1, s1).unwrap();
    if let Some(HeapObject::Object { fields, .. }) = heap.get(obj) {
        assert_eq!(fields.len(), 2);
    } else {
        panic!("expected object");
    }
    assert_eq!(
        heap.obj_set_slot(obj, 1, RedValue::from_int(99)).unwrap(),
        RedValue::from_int(99)
    );
    assert_eq!(heap.obj_get_slot(obj, 1).unwrap(), RedValue::from_int(99));
    assert_eq!(
        heap.obj_set_slot(obj, 5, RedValue::from_int(1)),
        Err(HeapError::IndexOutOfBounds)
    );
}

#[test]
fn test_ir_div_mod_codegen_known_ints_eq_and_fused_branches() {
    // 1. Direct IR verification of Inst::Div and Inst::Mod across both Primer & Sealed optimization.
    let dir = TempDir::new("ir_divmod");
    let slab = dir.0.join("ir_divmod.red.dust");
    let mut b = IrBuilder::new();
    let a = b.param(0);
    let d = b.param(1);
    let q = b.div(a, d);
    let r = b.rem(a, d);
    let c = b.const_i64(100);
    let sum = b.add(q, r);
    let total = b.add(sum, c);
    b.ret(total);
    let ir = b.build().expect("valid ir");

    let x86 = compile_x86_64(&ir).expect("x86_64 codegen with Div/Mod");
    assert!(!x86.is_empty());
    let arm = compile_aarch64(&ir).expect("aarch64 codegen with Div/Mod");
    assert!(!arm.is_empty());

    let mut engine = CodeKvEngine::open(&slab, 16, 256 * 1024).expect("open");
    assert_eq!(
        engine
            .paint_tiered(
                0,
                SlotKey::from_parts("divmod", b"v1", 1),
                CoatQuality::Sealed,
                &ir
            )
            .unwrap(),
        PaintOutcome::Painted(CoatQuality::Sealed)
    );
    // (-23 / 5) + (-23 % 5) + 100 = -4 + (-3) + 100 = 93
    assert_eq!(engine.call(0, -23, 5, 0).0, 93);
    // (47 / 6) + (47 % 6) + 100 = 7 + 5 + 100 = 112
    assert_eq!(engine.call(0, 47, 6, 0).0, 112);

    // 2. End-to-end Ruby: known_ints, inline div/mod, eq/ne (int/nil/sym/bool/float), and divide-by-zero safety
    let ruby_slab = dir.0.join("ruby_opt.red.dust");
    let src = r#"
def compute_known(n, dyn_arg)
  i = 0
  acc = 0
  while i < n && i != 999
    q = i / 7
    r = i % 5
    if r == 0 || r == 3
      acc += q + 1
    else
      acc -= r
    end
    i += 1
  end
  sym_ok = (:alpha == :alpha) && (:alpha != :beta)
  nil_ok = (nil == nil) && (nil != false) && (1 == 1.0)
  div_float = 7.5 / 2.5
  neg_check = (-23 / 5) + (-23 % 5)
  dyn_check = dyn_arg / 3
  [acc, sym_ok, nil_ok, div_float, neg_check, dyn_check]
end

def div_zero_worker(state, msg)
  10 / msg
end

def main(state, msg)
  res = compute_known(20, 14)
  w = spawn(:div_zero_worker, 0)
  send(w, 0)
  [res, w]
end
"#;
    let sys = ActorSystem::open(&ruby_slab, 64, 1024 * 1024, 2, 2000).expect("open ruby");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load ruby");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run ruby");
    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };

    // Expected acc for 0..20:
    // i=0..19: verify manually
    let mut expected_acc = 0i64;
    for i in 0..20i64 {
        let q = i / 7;
        let r = i % 5;
        if r == 0 || r == 3 {
            expected_acc += q + 1;
        } else {
            expected_acc -= r;
        }
    }
    assert_eq!(
        items[0],
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(expected_acc).0),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Float(3.0),
            DetachedValue::Imm(RedValue::from_int(-7).0),
            DetachedValue::Imm(RedValue::from_int(4).0),
        ])
    );

    let DetachedValue::Imm(w_raw) = items[1] else {
        panic!("expected worker pid");
    };
    let w_pid = ActorId(RedValue(w_raw).as_pid().expect("pid"));
    assert_eq!(
        sys.actor_status(w_pid),
        Some(ActorStatus::Dead(ExitReason::Crashed(-11))),
        "divide-by-zero must abort cleanly with -11 without trapping process"
    );
}
