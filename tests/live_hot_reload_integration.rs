use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    class_shape, intern_symbol, load_ruby_file, load_ruby_program, reload_ruby_file_if_changed,
    run_ruby_main, ActorHeap, ActorId, ActorSystem, CoatQuality, DetachedValue, HeapError,
    HeapObject, RedValue, RED_NIL, RED_UNDEF,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_milestone_b_{name}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn live_object_shape_evolution_is_append_only_and_grows_safely() {
    let tmp = TempDir::new("shape_evolution");
    let slab = tmp.path("shape.red.dust");

    let src_v1 = r#"
class EvolvedBox
  attr_reader :a, :b

  def initialize(a, b)
    @a = a
    @b = b
  end
end

def main(state, msg)
  EvolvedBox.new(10, 20)
end
"#;

    // Deliberately reorder @b before @a and introduce @c and @d.
    let src_v2 = r#"
class EvolvedBox
  attr_accessor :d, :c, :b, :a

  def initialize(a, b)
    @b = b
    @a = a
    @c = 0
    @d = 0
  end
end

def main(state, msg)
  msg.c = 99
  [msg.a, msg.b, msg.c, msg.d]
end
"#;

    let sys = ActorSystem::open(&slab, 64, 256 * 1024, 2, 1000).expect("open");
    let p1 = load_ruby_program(&sys, src_v1, CoatQuality::Sealed).expect("load v1");
    let m1 = sys.manifest().expect("manifest v1");
    assert_eq!(
        m1.class_fields.get("EvolvedBox").map(Vec::as_slice),
        Some(&["@a".to_string(), "@b".to_string()][..])
    );

    // Create a live v1 object carrying only 2 slots: [@a, @b].
    let old_obj = run_ruby_main(
        &sys,
        &p1,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("create v1 object");
    match &old_obj {
        DetachedValue::Object { fields, .. } => assert_eq!(fields.len(), 2),
        other => panic!("expected Object, got {other:?}"),
    }

    // Live reload v2: existing indices 0=@a, 1=@b MUST stay fixed, @c/@d append after them.
    let p2 = load_ruby_program(&sys, src_v2, CoatQuality::Sealed).expect("load v2");
    let m2 = sys.manifest().expect("manifest v2");
    let evolved_fields = m2
        .class_fields
        .get("EvolvedBox")
        .expect("EvolvedBox class_fields");
    assert_eq!(evolved_fields[0], "@a");
    assert_eq!(evolved_fields[1], "@b");
    assert_eq!(evolved_fields.len(), 4);
    assert!(evolved_fields.contains(&"@c".to_string()));
    assert!(evolved_fields.contains(&"@d".to_string()));

    // Pass the old 2-field object into v2 code: OBJ_SET_SLOT grows fields and OBJ_GET_SLOT reads nil for @d.
    let res = run_ruby_main(&sys, &p2, old_obj, Duration::from_secs(2)).expect("run v2");
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(10).0),
            DetachedValue::Imm(RedValue::from_int(20).0),
            DetachedValue::Imm(RedValue::from_int(99).0),
            DetachedValue::Imm(RED_NIL),
        ])
    );

    // Verify direct heap behavior: reading beyond fields returns nil; writing within
    // registered evolved shape grows fields with exact symbol IDs; writing past shape errors.
    let cls_sym = intern_symbol("EvolvedBox");
    let shape_id = class_shape(cls_sym).expect("class shape registered");
    let mut heap = ActorHeap::new();
    let sym_a = intern_symbol("@a");
    let sym_b = intern_symbol("@b");
    let h = heap.alloc_object(cls_sym).expect("alloc");
    if let Some(HeapObject::Object { fields, .. }) = heap.get_mut(h) {
        fields.push((sym_a, RedValue::from_int(1)));
        fields.push((sym_b, RedValue::from_int(2)));
    }
    assert_eq!(heap.obj_get_slot(h, 3).unwrap(), RedValue::nil());
    heap.obj_set_slot(h, 3, RedValue::from_int(77)).unwrap();
    if let Some(HeapObject::Object { fields, .. }) = heap.get(h) {
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[2].1, RedValue(RED_UNDEF));
        assert_eq!(heap.obj_get_slot(h, 2).unwrap(), RedValue::nil());
        assert_eq!(fields[3].1, RedValue::from_int(77));
        assert_eq!(fields[2].0, intern_symbol(&evolved_fields[2]));
        assert_eq!(fields[3].0, intern_symbol(&evolved_fields[3]));
    }
    assert!(shape_id > 0);
    assert_eq!(
        heap.obj_set_slot(h, 9, RedValue::from_int(1)),
        Err(HeapError::IndexOutOfBounds)
    );
}

#[test]
fn live_reload_handles_unchanged_syntax_error_and_atomic_hot_swap() {
    let tmp = TempDir::new("watch_reload");
    let app_path = tmp.path("server.rb");
    let slab_path = tmp.path("server.rb.red.dust");

    fs::write(
        &app_path,
        "def compute(x)\n  x + 10\nend\n\ndef main(state, msg)\n  compute(msg)\nend\n",
    )
    .expect("write v1");

    let sys = ActorSystem::open(&slab_path, 64, 256 * 1024, 2, 1000).expect("open");
    let p1 = load_ruby_file(&sys, &app_path, CoatQuality::Sealed).expect("load v1");
    let main_slot = p1.entry_slot;

    // Spawn a persistent actor (note: wait for turn 1) and check initial behavior.
    let pid1 = sys.spawn(main_slot, RED_NIL);
    assert!(sys.send_detached(
        ActorId(0),
        pid1,
        DetachedValue::Imm(RedValue::from_int(5).0)
    ));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_detached_state(pid1),
        Some(DetachedValue::Imm(RedValue::from_int(15).0))
    );

    // Unchanged file: poll returns Ok(None) with zero recompile.
    assert!(
        reload_ruby_file_if_changed(&sys, &app_path, CoatQuality::Sealed)
            .expect("poll unchanged")
            .is_none()
    );

    // Write broken syntax: reload fails safely without corrupting the live dispatch slot.
    fs::write(&app_path, "def compute(x\n  BROKEN !!!\n").expect("write broken");
    assert!(reload_ruby_file_if_changed(&sys, &app_path, CoatQuality::Sealed).is_err());
    let pid_still_v1 = sys.spawn(main_slot, RED_NIL);
    assert!(sys.send_detached(
        ActorId(0),
        pid_still_v1,
        DetachedValue::Imm(RedValue::from_int(5).0)
    ));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_detached_state(pid_still_v1),
        Some(DetachedValue::Imm(RedValue::from_int(15).0))
    );

    // Write valid v2: reload atomically swaps compute (+ transitively main if inlined) on same SlotId.
    fs::write(
        &app_path,
        "def compute(x)\n  x * 100\nend\n\ndef main(state, msg)\n  compute(msg)\nend\n",
    )
    .expect("write v2");
    let reloaded = reload_ruby_file_if_changed(&sys, &app_path, CoatQuality::Sealed)
        .expect("reload v2")
        .expect("must detect change");
    assert_eq!(reloaded.entry_slot, main_slot);
    assert!(reloaded.cold_compiled >= 1);

    // Verify the SAME already-live actor pid1 receives message 2 and executes v2 code!
    assert!(sys.send_detached(
        ActorId(0),
        pid1,
        DetachedValue::Imm(RedValue::from_int(5).0)
    ));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_detached_state(pid1),
        Some(DetachedValue::Imm(RedValue::from_int(500).0))
    );
}

#[test]
fn concurrent_hot_reload_never_drops_to_interpreter_fallback() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::thread;

    let tmp = TempDir::new("concurrent_zero_gap");
    let app_path = tmp.path("svc.rb");
    let slab_path = tmp.path("svc.red.dust");

    let make_src = |ver: i64| {
        format!(
            r#"
class Counter
  attr_accessor :hits

  def initialize
    @hits = 0
  end

  def ver
    {ver}
  end

  def step
    @hits += 1
    @hits
  end
end

def worker(state, msg)
  if state.nil?
    state = Counter.new
  end
  if type_of(msg) == 8
    reply_to = msg[0]
    seq = msg[1]
    send(reply_to, [state.ver, state.step, seq])
  end
  state
end

def client(state, msg)
  target = msg[0]
  seq = msg[1]
  send(target, [self_pid, seq])
  receive
end

def main(state, msg)
  worker(state, msg)
end
"#
        )
    };

    fs::write(&app_path, make_src(1)).expect("write v1");
    let sys = Arc::new(ActorSystem::open(&slab_path, 64, 512 * 1024, 4, 5000).expect("open"));
    let p1 = load_ruby_file(&sys, &app_path, CoatQuality::Sealed).expect("load v1");
    let worker_slot = p1.slot_ids["worker"];
    let client_slot = p1.slot_ids["client"];
    let worker_pid = sys.spawn(worker_slot, RED_NIL);

    let stop = Arc::new(AtomicBool::new(false));
    let sys_t = Arc::clone(&sys);
    let stop_t = Arc::clone(&stop);
    let hammer = thread::spawn(move || {
        let mut seq = 0i64;
        let mut seen = Vec::new();
        while !stop_t.load(Ordering::Acquire) {
            let cpid = sys_t.spawn(client_slot, RED_NIL);
            let req = DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_pid(worker_pid.0).0),
                DetachedValue::Imm(RedValue::from_int(seq).0),
            ]);
            assert!(sys_t.send_detached(ActorId(0), cpid, req));
            assert!(sys_t.wait_idle(Duration::from_secs(2)));
            let out = sys_t
                .actor_detached_state(cpid)
                .expect("client must have state");
            match out {
                DetachedValue::Array(items) if items.len() == 3 => {
                    let DetachedValue::Imm(raw_ver) = items[0] else {
                        panic!("non-int version: {items:?}");
                    };
                    let ver = RedValue(raw_ver).as_int().expect("ver int");
                    assert!(
                        (1..=4).contains(&ver),
                        "unexpected version {ver} (possible fallback!)"
                    );
                    seen.push(ver);
                }
                other => panic!("unexpected reply during live reload: {other:?}"),
            }
            seq += 1;
        }
        seen
    });

    for ver in 2..=4 {
        thread::sleep(Duration::from_millis(20));
        fs::write(&app_path, make_src(ver)).expect("write next version");
        let res = reload_ruby_file_if_changed(&sys, &app_path, CoatQuality::Sealed)
            .expect("reload ok")
            .expect("reload changed");
        assert!(res.cold_compiled >= 1);
    }
    thread::sleep(Duration::from_millis(30));
    stop.store(true, Ordering::Release);
    let seen = hammer.join().expect("hammer thread");
    assert!(
        seen.contains(&1) && seen.contains(&4),
        "expected traffic to observe v1 and v4, saw {:?}",
        seen.iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
    );
}
