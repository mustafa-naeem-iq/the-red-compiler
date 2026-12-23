use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use red_compiler::regex_engine::FLAG_I;
use red_compiler::{
    intern_symbol, load_ruby_program, ActorHeap, ActorId, ActorStatus, ActorSystem, CoatQuality,
    HeapError, RedValue, RED_NIL, RED_TYPE_ARRAY, RED_TYPE_CLOSURE, RED_TYPE_FROZEN_BIN,
    RED_TYPE_MAP, RED_TYPE_OBJECT, RED_TYPE_RANGE, RED_TYPE_REGEX, RED_TYPE_STR,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempSlab(PathBuf);

impl TempSlab {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_arena_heap_{name}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir.join("test.red.dust"))
    }
}

impl Drop for TempSlab {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn actor_heap_is_lazy_16_bytes() {
    assert_eq!(size_of::<ActorHeap>(), 16);
    let mut heap = ActorHeap::new();
    assert_eq!(heap.arena_bytes(), 0);
    assert_eq!(heap.arena_dead_bytes(), 0);
    assert_eq!(heap.object_count(), 0);
    assert_eq!(heap.word_count(), 0);
    assert!(!heap.needs_compaction());

    // First allocation instantiates the arena lazily.
    let s = heap.alloc_str("hi").unwrap();
    assert!(heap.arena_bytes() > 0);
    assert!(heap.contains(s));

    // O(1) bulk drop resets to zero bytes.
    heap.clear();
    assert_eq!(heap.arena_bytes(), 0);
    assert_eq!(heap.object_count(), 0);
    assert!(!heap.contains(s));
}

#[test]
fn contiguous_bump_growth_for_all_slot_variants() {
    let mut heap = ActorHeap::new();

    // Str (tail and non-tail growth)
    let s1 = heap.alloc_str("ab").unwrap();
    let s2 = heap.alloc_str("cd").unwrap();
    let s_tail = heap.alloc_str("ef").unwrap();
    heap.str_push(s_tail, s2).unwrap();
    assert_eq!(heap.arena_dead_bytes(), 0);
    assert_eq!(heap.str_bytes(s_tail).unwrap(), "efcd");
    heap.str_push(s1, s2).unwrap();
    assert_eq!(heap.arena_dead_bytes(), 2);
    assert_eq!(heap.str_bytes(s1).unwrap(), "abcd");
    assert_eq!(heap.type_of(s1), RED_TYPE_STR);

    // Array (non-tail growth)
    let a1 = heap.alloc_array([RedValue::from_int(1)]).unwrap();
    let a_tail = heap.alloc_array([RedValue::from_int(2)]).unwrap();
    heap.arr_push(a_tail, RedValue::from_int(3)).unwrap();
    heap.arr_push(a1, RedValue::from_int(4)).unwrap();
    heap.arr_push(a1, RedValue::from_int(5)).unwrap();
    assert_eq!(heap.arr_len(a1).unwrap(), 3);
    assert_eq!(heap.array_slice(a1).unwrap().len(), 3);
    assert_eq!(heap.type_of(a1), RED_TYPE_ARRAY);

    // Object (non-tail field growth)
    let f1 = intern_symbol("@x");
    let f2 = intern_symbol("@y");
    let o1 = heap.alloc_object(intern_symbol("Pt")).unwrap();
    let o2 = heap.alloc_object(intern_symbol("Pt")).unwrap();
    heap.obj_set_field(o1, f1, RedValue::from_int(10)).unwrap();
    heap.obj_set_field(o2, f1, RedValue::from_int(20)).unwrap();
    heap.obj_set_field(o1, f2, RedValue::from_int(30)).unwrap();
    assert_eq!(heap.obj_fields(o1).unwrap().len(), 2);
    assert_eq!(heap.obj_get_field(o1, f2).unwrap(), RedValue::from_int(30));
    assert_eq!(heap.type_of(o1), RED_TYPE_OBJECT);

    // Closure
    let c = heap
        .alloc_closure(7, [RedValue::from_int(42), s1])
        .unwrap();
    assert!(heap.is_closure(c));
    assert_eq!(heap.closure_slot(c), Some(7));
    assert_eq!(heap.closure_env_get(c, 0).unwrap(), RedValue::from_int(42));
    assert_eq!(heap.type_of(c), RED_TYPE_CLOSURE);

    // Map (grows past index threshold)
    let m = heap.alloc_map(Vec::new()).unwrap();
    for i in 0..20i64 {
        heap.map_set(m, RedValue::from_int(i), RedValue::from_int(i * 3))
            .unwrap();
    }
    assert!(heap.is_map(m));
    assert_eq!(heap.map_len(m).unwrap(), 20);
    assert_eq!(heap.map_get(m, RedValue::from_int(19)).unwrap(), RedValue::from_int(57));
    assert_eq!(heap.type_of(m), RED_TYPE_MAP);

    // Range
    let r = heap.alloc_range(5, 10, true).unwrap();
    assert_eq!(heap.range_len(r).unwrap(), 5);
    assert_eq!(heap.type_of(r), RED_TYPE_RANGE);

    // Regex
    let re = heap.alloc_regex("foo+".to_string(), FLAG_I).unwrap();
    assert_eq!(heap.regex_parts(re), Some(("foo+", FLAG_I)));
    assert_eq!(heap.type_of(re), RED_TYPE_REGEX);

    // FrozenBin (Arc zero-copy)
    let arc: Arc<[u8]> = Arc::from(b"immutable".as_slice());
    let fb = heap.alloc_frozen_bin(Arc::clone(&arc)).unwrap();
    assert!(Arc::ptr_eq(&heap.frozen_bin_arc(fb).unwrap(), &arc));
    assert_eq!(heap.type_of(fb), RED_TYPE_FROZEN_BIN);
    assert_eq!(heap.str_push(fb, s1), Err(HeapError::ImmutableObject));
}

#[test]
fn str_concat_and_str_push_handle_self_aliasing() {
    let mut heap = ActorHeap::new();

    let s = heap.alloc_str("ha").unwrap();
    // Self-aliasing str_concat
    let c = heap.str_concat(s, s).unwrap();
    assert_eq!(heap.str_bytes(c).unwrap(), "haha");

    // Self-aliasing str_push at tail (in-place tail extension)
    let t = heap.alloc_str("abc").unwrap();
    heap.str_push(t, t).unwrap();
    assert_eq!(heap.str_bytes(t).unwrap(), "abcabc");

    // Self-aliasing str_push NOT at tail (relocation via copy_within)
    let _blocker = heap.alloc_str("BLOCK").unwrap();
    heap.str_push(t, t).unwrap();
    assert_eq!(heap.str_bytes(t).unwrap(), "abcabcabcabc");
    heap.str_push(t, t).unwrap();
    assert_eq!(heap.str_bytes(t).unwrap(), "abcabcabcabcabcabcabcabc");
}

#[test]
fn immediate_root_gc_returns_exact_reclaimed_count_and_preserves_words() {
    let mut heap = ActorHeap::new();
    let off = heap.alloc_words(4).unwrap();
    heap.store_word(off + 2, 12345).unwrap();

    for i in 0..50 {
        let _ = heap.alloc_str(format!("tmp_{i}")).unwrap();
    }
    assert_eq!(heap.object_count(), 50);

    let (nr, reclaimed) = heap.collect_garbage(RedValue::from_int(99));
    assert_eq!(nr, RedValue::from_int(99));
    assert_eq!(reclaimed, 50);
    assert_eq!(heap.object_count(), 0);
    assert_eq!(heap.arena_bytes(), 0);
    assert_eq!(heap.arena_dead_bytes(), 0);
    assert_eq!(heap.load_word(off + 2), Some(12345));
}

#[test]
fn compacting_gc_handles_cycles_zeros_dead_bytes_and_rebuilds_map_index() {
    let mut heap = ActorHeap::new();
    let off = heap.alloc_words(2).unwrap();
    heap.store_word(off, 777).unwrap();

    // Build cyclic Array <-> Object <-> Map graph
    let arr = heap.alloc_array(Vec::new()).unwrap();
    let obj = heap.alloc_object(intern_symbol("Node")).unwrap();
    let map = heap.alloc_map(Vec::new()).unwrap();

    let f_self = intern_symbol("@self");
    let f_map = intern_symbol("@map");
    heap.obj_set_field(obj, f_self, arr).unwrap();
    heap.obj_set_field(obj, f_map, map).unwrap();
    heap.arr_push(arr, obj).unwrap();

    // Populate map well past RED_MAP_INDEX_THRESHOLD (8) with string + int keys
    let mut str_keys = Vec::new();
    for i in 0..64i64 {
        let k = if i % 2 == 0 {
            let sk = heap.alloc_str(format!("key_{i}")).unwrap();
            str_keys.push((i, sk));
            sk
        } else {
            RedValue::from_int(i)
        };
        heap.map_set(map, k, RedValue::from_int(i * 10)).unwrap();
    }
    let k_cycle = heap.alloc_str("cycle").unwrap();
    heap.map_set(map, k_cycle, arr).unwrap();

    // Generate non-tail dead bytes and unreachable objects
    let mut churn = heap.alloc_str("x").unwrap();
    let _blocker = heap.alloc_str("blocker").unwrap();
    for _ in 0..10 {
        let chunk = heap.alloc_str("0123456789abcdef").unwrap();
        let next = heap.alloc_str("next").unwrap();
        heap.str_push(churn, chunk).unwrap();
        churn = next;
        let _ = heap.alloc_str("garbage").unwrap();
    }
    assert!(heap.arena_dead_bytes() > 0);

    let (new_arr, reclaimed) = heap.collect_garbage(arr);
    assert!(reclaimed >= 20);
    assert_eq!(heap.arena_dead_bytes(), 0);
    assert!(!heap.needs_compaction());
    assert_eq!(heap.load_word(off), Some(777));

    // Cycle integrity
    let new_obj = heap.arr_get(new_arr, 0).unwrap();
    assert_eq!(heap.obj_get_field(new_obj, f_self).unwrap(), new_arr);
    let new_map = heap.obj_get_field(new_obj, f_map).unwrap();
    assert_eq!(heap.map_len(new_map).unwrap(), 65);

    // Indexed lookup works after GC rebuild for both string and int keys
    let k_cycle_new = heap.alloc_str("cycle").unwrap();
    assert_eq!(heap.map_get(new_map, k_cycle_new).unwrap(), new_arr);
    let k_42 = heap.alloc_str("key_42").unwrap();
    assert_eq!(heap.map_get(new_map, k_42).unwrap(), RedValue::from_int(420));
    assert_eq!(heap.map_get(new_map, RedValue::from_int(63)).unwrap(), RedValue::from_int(630));
}

#[test]
fn needs_compaction_triggers_gc_in_actor_system() {
    let tmp = TempSlab::new("auto_compact");
    let sys = ActorSystem::open(&tmp.0, 16, 128 * 1024, 1, 2000).expect("open");

    // Persistent actor with only 3 live heap objects ([h1, h2], h1, h2),
    // far below gc_threshold (128). Alternating index rebuilds across h1 and h2
    // accumulate non-tail dead_bytes > 64 KiB and >= 50% of arena_bytes,
    // which must trigger automatic compaction GC.
    let src = r#"
def churner(state, msg)
  pair = if state.nil?
    h1 = {}
    h2 = {}
    i = 0
    while i < 20
      h1[i] = i
      h2[i] = i
      i += 1
    end
    [h1, h2]
  else
    state
  end
  h1 = pair[0]
  h2 = pair[1]
  base = msg * 100
  j = 0
  while j < 15
    h1[base + j] = j
    h2[base + j] = j
    j += 1
  end
  j = 0
  while j < 15
    h1.delete(base + j)
    h2.delete(base + j)
    j += 1
  end
  pair
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let slot = prog.slot_names.iter().position(|n| n == "churner").unwrap() as u32;
    let pid = sys.spawn(slot, RED_NIL);

    for i in 1..=250i64 {
        assert!(sys.send(ActorId(0), pid, RedValue::from_int(i).0));
    }
    assert!(sys.wait_idle(Duration::from_secs(5)));
    assert_eq!(sys.actor_status(pid), Some(ActorStatus::Waiting));

    let obj_count = sys.actor_heap_object_count(pid).expect("obj count");
    assert!(obj_count < 128, "expected low object count, got {obj_count}");

    let metrics = sys.metrics();
    assert!(
        metrics.gc_collections > 0,
        "expected needs_compaction() to trigger GC even with obj_count={obj_count}"
    );
}
