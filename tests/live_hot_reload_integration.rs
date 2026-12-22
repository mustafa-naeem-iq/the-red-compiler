use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    class_shape, intern_symbol, load_ruby_file, load_ruby_program, reload_ruby_file_if_changed,
    run_ruby_main, ActorHeap, ActorId, ActorSystem, CoatQuality, DetachedValue, HeapError,
    HeapObject, RedValue, RED_NIL,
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
    let old_obj = run_ruby_main(&sys, &p1, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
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
        assert_eq!(fields[2].1, RedValue::nil());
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
    assert!(reload_ruby_file_if_changed(&sys, &app_path, CoatQuality::Sealed)
        .expect("poll unchanged")
        .is_none());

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
