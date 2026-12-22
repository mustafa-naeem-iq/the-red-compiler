use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::engine::CodeKvEngine;
use red_compiler::hash::SlotKey;
use red_compiler::{
    load_ruby_file, load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue,
    ManifestFileEntry, RedValue, SlabManifest, RED_NIL,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_milestone_a_{name}_{}_{}",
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
fn manifest_persists_across_reopen_and_compaction() {
    let tmp = TempDir::new("compact_manifest");
    let slab = tmp.path("cache.red.dust");

    let mut manifest = SlabManifest {
        files: vec![ManifestFileEntry {
            path: "/tmp/example.rb".to_string(),
            mtime_ns: 123_456_789,
            size: 42,
            content_hash: 0xDEAD_BEEF,
        }],
        symbols: vec!["Object".to_string(), "Calc".to_string()],
        shapes: vec![vec![], vec![1]],
        class_ancestors: vec![("Calc".to_string(), vec!["Object".to_string()])],
        class_fields: [("Calc".to_string(), vec!["@x".to_string()])]
            .into_iter()
            .collect(),
        slot_map: [("Calc#add".to_string(), 0), ("__main__".to_string(), 1)]
            .into_iter()
            .collect(),
        next_slot_id: 2,
        entry_slot: 1,
        slot_names: vec!["Calc#add".to_string(), "__main__".to_string()],
        dispatch_entries: Vec::new(),
        slot_debug_entries: Vec::new(),
    };

    {
        let mut engine = CodeKvEngine::open(&slab, 16, 64 * 1024).expect("open engine");
        let code = [0xC0u8, 0x03, 0x5F, 0xD6];
        let k1 = SlotKey::from_parts("ns:a", b"v1", 1);
        let k2 = SlotKey::from_parts("ns:a", b"v2", 1);
        engine
            .paint(0, k1, CoatQuality::Primer, &[], &code)
            .expect("paint v1");
        engine
            .paint(0, k2, CoatQuality::Sealed, &[], &code)
            .expect("paint v2");
        engine.set_manifest(&manifest).expect("write manifest v1");
        manifest.next_slot_id = 3;
        engine.set_manifest(&manifest).expect("write manifest v2");
        assert_eq!(engine.manifest(), Some(&manifest));
        assert!(engine.superseded_buckets() >= 2);
        let stats = engine.compact().expect("compact");
        assert_eq!(stats.live_buckets, 1);
        assert_eq!(engine.superseded_buckets(), 0);
        assert_eq!(engine.manifest(), Some(&manifest));
    }

    let reopened = CodeKvEngine::open(&slab, 16, 64 * 1024).expect("reopen engine");
    assert_eq!(reopened.manifest(), Some(&manifest));
    assert_eq!(reopened.quality(0), CoatQuality::Sealed);
}

#[test]
fn per_function_slotkey_recompiles_only_modified_function() {
    let tmp = TempDir::new("surgical_slotkey");
    let slab = tmp.path("app.red.dust");

    let src_v1 = r#"
def alpha(x)
  x + 10
end

def beta(x)
  x + 20
end

def main(state, msg)
  alpha(msg) + beta(msg)
end
"#;

    let src_v2 = r#"
def alpha(x)
  x + 10
end

def beta(x)
  x + 99
end

def main(state, msg)
  alpha(msg) + beta(msg)
end
"#;

    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 1000).expect("open");
    let p1 = load_ruby_program(&sys, src_v1, CoatQuality::Sealed).expect("load v1");
    assert_eq!(p1.cold_compiled, 3);
    assert_eq!(p1.warm_hits, 0);
    let r1 = run_ruby_main(
        &sys,
        &p1,
        DetachedValue::Imm(RedValue::from_int(5).0),
        Duration::from_secs(2),
    )
    .expect("run v1");
    assert_eq!(r1, DetachedValue::Imm(RedValue::from_int(40).0));

    let p2 = load_ruby_program(&sys, src_v2, CoatQuality::Sealed).expect("load v2");
    assert_eq!(
        p2.slot_ids.get("alpha"),
        p1.slot_ids.get("alpha"),
        "alpha SlotId must remain stable"
    );
    assert_eq!(
        p2.slot_ids.get("beta"),
        p1.slot_ids.get("beta"),
        "beta SlotId must remain stable"
    );
    assert_eq!(
        p2.slot_ids.get("main"),
        p1.slot_ids.get("main"),
        "main SlotId must remain stable"
    );
    assert!(
        p2.warm_hits >= 1,
        "unchanged alpha (and main if not inlined) must stay warm, got cold={} warm={}",
        p2.cold_compiled,
        p2.warm_hits
    );
    assert!(
        p2.cold_compiled <= 2,
        "only beta (and caller if it inlined beta) may recompile, got cold={} warm={}",
        p2.cold_compiled,
        p2.warm_hits
    );

    let r2 = run_ruby_main(
        &sys,
        &p2,
        DetachedValue::Imm(RedValue::from_int(5).0),
        Duration::from_secs(2),
    )
    .expect("run v2");
    assert_eq!(r2, DetachedValue::Imm(RedValue::from_int(119).0));
}

#[test]
fn transitive_rev_deps_invalidation_across_restart() {
    let tmp = TempDir::new("rev_deps_restart");
    let slab = tmp.path("inlined.red.dust");

    let src_v1 = r#"
def tiny_helper(x)
  x + 1
end

def main(state, msg)
  tiny_helper(msg) * 2
end
"#;

    let src_v2 = r#"
def tiny_helper(x)
  x + 100
end

def main(state, msg)
  tiny_helper(msg) * 2
end
"#;

    {
        let sys1 = ActorSystem::open(&slab, 32, 256 * 1024, 2, 1000).expect("open sys1");
        let p1 = load_ruby_program(&sys1, src_v1, CoatQuality::Sealed).expect("load v1");
        let r1 = run_ruby_main(
            &sys1,
            &p1,
            DetachedValue::Imm(RedValue::from_int(4).0),
            Duration::from_secs(2),
        )
        .expect("run v1");
        assert_eq!(r1, DetachedValue::Imm(RedValue::from_int(10).0));
    }

    {
        let sys2 = ActorSystem::open(&slab, 32, 256 * 1024, 2, 1000).expect("open sys2");
        let p2 = load_ruby_program(&sys2, src_v2, CoatQuality::Sealed).expect("load v2");
        let r2 = run_ruby_main(
            &sys2,
            &p2,
            DetachedValue::Imm(RedValue::from_int(4).0),
            Duration::from_secs(2),
        )
        .expect("run v2");
        assert_eq!(r2, DetachedValue::Imm(RedValue::from_int(208).0));
    }
}

#[test]
fn persistent_slot_ids_do_not_shift_when_method_added_at_top() {
    let tmp = TempDir::new("persistent_slot_ids");
    let slab = tmp.path("slots.red.dust");

    let src_v1 = r#"
class Calc
  def compute(x)
    x * 3
  end
end

def main(state, msg)
  c = Calc.new
  c.compute(msg)
end
"#;

    let src_v2 = r#"
class Calc
  def brand_new_top(x)
    x + 7
  end

  def compute(x)
    x * 3
  end
end

def main(state, msg)
  c = Calc.new
  c.compute(msg) + c.brand_new_top(msg)
end
"#;

    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 1000).expect("open");
    let p1 = load_ruby_program(&sys, src_v1, CoatQuality::Sealed).expect("load v1");
    let compute_sid_v1 = *p1.slot_ids.get("Calc#compute").expect("compute slot v1");
    let main_sid_v1 = *p1.slot_ids.get("main").expect("main slot v1");

    let p2 = load_ruby_program(&sys, src_v2, CoatQuality::Sealed).expect("load v2");
    let compute_sid_v2 = *p2.slot_ids.get("Calc#compute").expect("compute slot v2");
    let main_sid_v2 = *p2.slot_ids.get("main").expect("main slot v2");
    let new_top_sid = *p2
        .slot_ids
        .get("Calc#brand_new_top")
        .expect("brand_new_top slot");

    assert_eq!(compute_sid_v2, compute_sid_v1);
    assert_eq!(main_sid_v2, main_sid_v1);
    assert!(
        new_top_sid > main_sid_v1 && new_top_sid > compute_sid_v1,
        "new method must append at a new SlotId without shifting existing slots"
    );

    let r2 = run_ruby_main(
        &sys,
        &p2,
        DetachedValue::Imm(RedValue::from_int(5).0),
        Duration::from_secs(2),
    )
    .expect("run v2");
    assert_eq!(r2, DetachedValue::Imm(RedValue::from_int(27).0));
}

#[test]
fn load_ruby_file_manifest_warm_boot_writes_zero_bytes_and_detects_dep_edits() {
    let tmp = TempDir::new("zero_parse_boot");
    let helper_path = tmp.path("helper.rb");
    let app_path = tmp.path("app.rb");
    let slab_path = tmp.path("app.rb.red.dust");

    fs::write(&helper_path, "def helper_val\n  40\nend\n").expect("write helper");
    fs::write(
        &app_path,
        "require_relative \"helper\"\nhelper_val + 2\n",
    )
    .expect("write app");

    let len_after_cold;
    {
        let sys1 = ActorSystem::open(&slab_path, 32, 256 * 1024, 2, 1000).expect("open sys1");
        let p1 = load_ruby_file(&sys1, &app_path, CoatQuality::Sealed).expect("cold load");
        assert_eq!(p1.cold_compiled, 2);
        assert_eq!(p1.warm_hits, 0);
        let manifest = sys1.manifest().expect("manifest must be persisted");
        assert_eq!(manifest.files.len(), 2);
        let out = run_ruby_main(&sys1, &p1, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
            .expect("run cold");
        assert_eq!(out, DetachedValue::Imm(RedValue::from_int(42).0));
        len_after_cold = fs::metadata(&slab_path).expect("slab metadata").len();
    }

    // Warm reopen with unchanged files: zero compiles and zero bytes appended.
    {
        let sys2 = ActorSystem::open(&slab_path, 32, 256 * 1024, 2, 1000).expect("open sys2");
        let p2 = load_ruby_file(&sys2, &app_path, CoatQuality::Sealed).expect("warm load");
        assert_eq!(p2.cold_compiled, 0);
        assert_eq!(p2.warm_hits, 2);
        let len_after_warm = fs::metadata(&slab_path).expect("slab metadata").len();
        assert_eq!(len_after_warm, len_after_cold);
        let out = run_ruby_main(&sys2, &p2, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
            .expect("run warm");
        assert_eq!(out, DetachedValue::Imm(RedValue::from_int(42).0));
    }

    // Modify required dependency (different size/mtime): must detect change and update result.
    fs::write(&helper_path, "def helper_val\n  1000\nend\n").expect("update helper");
    {
        let sys3 = ActorSystem::open(&slab_path, 32, 256 * 1024, 2, 1000).expect("open sys3");
        let p3 = load_ruby_file(&sys3, &app_path, CoatQuality::Sealed).expect("reload");
        assert!(p3.cold_compiled >= 1);
        let out = run_ruby_main(&sys3, &p3, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
            .expect("run reloaded");
        assert_eq!(out, DetachedValue::Imm(RedValue::from_int(1002).0));
    }
}
