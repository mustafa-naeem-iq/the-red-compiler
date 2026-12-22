use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    link_and_load_pkg, load_ruby_file_with_pkgs, pack_ruby_file, pack_ruby_program, run_ruby_main,
    ActorSystem, CoatQuality, DetachedValue, RedPkg, RedValue, RelocKind,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_milestone_c_{name}_{}_{}",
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
fn red_pkg_binary_roundtrip_crc_and_explicit_relocations() {
    let tmp = TempDir::new("pkg_roundtrip");
    let pkg_path = tmp.path("geom.red.pkg");

    let src = r#"
class Point
  def initialize(x, y)
    @x = x
    @y = y
  end

  def sum
    @x + @y
  end
end

def make_and_sum(x, y)
  p = Point.new(x, y)
  p.sum
end
"#;

    let pkg = pack_ruby_program(src, "geom").expect("pack geom");
    assert_eq!(pkg.name, "geom");
    assert_eq!(pkg.source_lang, "ruby");
    assert!(!pkg.functions.is_empty());

    let mut kinds = HashSet::new();
    for f in &pkg.functions {
        for r in &f.relocations {
            kinds.insert(r.kind as u8);
        }
    }
    assert!(
        kinds.contains(&(RelocKind::SlotCall as u8)),
        "expected SlotCall relocations"
    );
    assert!(
        kinds.contains(&(RelocKind::SymbolImm as u8)),
        "expected SymbolImm relocations"
    );
    assert!(
        kinds.contains(&(RelocKind::ClassShapeImm as u8)),
        "expected ClassShapeImm relocations"
    );

    pkg.save(&pkg_path).expect("save pkg");
    let loaded = RedPkg::load(&pkg_path).expect("load pkg");
    assert_eq!(loaded, pkg);

    // Flip 1 byte in the payload -> CRC check must reject corruption.
    let mut bytes = fs::read(&pkg_path).expect("read pkg bytes");
    let last = bytes.len() - 5;
    bytes[last] ^= 0xFF;
    let bad_path = tmp.path("corrupt.red.pkg");
    fs::write(&bad_path, &bytes).expect("write corrupt");
    assert!(RedPkg::load(&bad_path).is_err());
}

#[test]
fn two_independent_pkgs_link_collision_free_and_call_from_live_ruby() {
    let tmp = TempDir::new("pkg_link_two");
    let slab = tmp.path("app.red.dust");
    let app_path = tmp.path("app.rb");
    let pkg_a_path = tmp.path("lib_a.red.pkg");
    let pkg_b_path = tmp.path("lib_b.red.pkg");

    let src_a = r#"
class BoxA
  def initialize(v)
    @v = v
  end
  def value
    @v + 10
  end
end

def lib_a_calc(x)
  b = BoxA.new(x)
  b.value
end
"#;

    let src_b = r#"
class BoxB
  def initialize(v)
    @v = v
  end
  def value
    @v * 3
  end
end

def lib_b_calc(x)
  b = BoxB.new(x)
  b.value
end
"#;

    // Both packages are packed independently with overlapping internal SlotIds starting at 0.
    let pkg_a = pack_ruby_program(src_a, "lib_a").expect("pack a");
    let pkg_b = pack_ruby_program(src_b, "lib_b").expect("pack b");
    pkg_a.save(&pkg_a_path).expect("save a");
    pkg_b.save(&pkg_b_path).expect("save b");

    let loaded_a = RedPkg::load(&pkg_a_path).expect("load a");
    let loaded_b = RedPkg::load(&pkg_b_path).expect("load b");

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let info_a = link_and_load_pkg(&sys, &loaded_a, CoatQuality::Sealed).expect("link a");
    let info_b = link_and_load_pkg(&sys, &loaded_b, CoatQuality::Sealed).expect("link b");

    // Ensure zero SlotId collisions across the two linked packages.
    let ids_a: HashSet<_> = info_a.slot_ids.values().copied().collect();
    let ids_b: HashSet<_> = info_b.slot_ids.values().copied().collect();
    assert!(
        ids_a.is_disjoint(&ids_b),
        "linked package SlotIds must not collide: a={ids_a:?} b={ids_b:?}"
    );

    fs::write(
        &app_path,
        "def main(state, msg)\n  lib_a_calc(msg) + lib_b_calc(msg)\nend\n",
    )
    .expect("write app");

    let prog =
        load_ruby_file_with_pkgs(&sys, &app_path, &[loaded_a, loaded_b], CoatQuality::Sealed)
            .expect("load app with pkgs");

    // Only app.rb should be tracked in manifest.files (immutable .red.pkg excluded from --watch).
    let manifest = sys.manifest().expect("manifest");
    assert_eq!(manifest.files.len(), 1);
    assert!(manifest.files[0].path.ends_with("app.rb"));

    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RedValue::from_int(5).0),
        Duration::from_secs(2),
    )
    .expect("run");
    // lib_a_calc(5) = 15, lib_b_calc(5) = 15 -> 30
    assert_eq!(out, DetachedValue::Imm(RedValue::from_int(30).0));
}

#[test]
fn updating_red_pkg_hot_swaps_and_invalidates_ruby_caller() {
    let tmp = TempDir::new("pkg_hotswap");
    let slab = tmp.path("hotswap.red.dust");
    let app_path = tmp.path("app.rb");

    fs::write(
        &app_path,
        "def main(state, msg)\n  pkg_bonus(msg) * 2\nend\n",
    )
    .expect("write app");

    let pkg_v1 = pack_ruby_program("def pkg_bonus(x)\n  x + 10\nend\n", "bonus").expect("pack v1");
    let pkg_v2 = pack_ruby_program("def pkg_bonus(x)\n  x + 100\nend\n", "bonus").expect("pack v2");

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let p1 =
        load_ruby_file_with_pkgs(&sys, &app_path, &[pkg_v1], CoatQuality::Sealed).expect("load v1");
    let r1 = run_ruby_main(
        &sys,
        &p1,
        DetachedValue::Imm(RedValue::from_int(4).0),
        Duration::from_secs(2),
    )
    .expect("run v1");
    assert_eq!(r1, DetachedValue::Imm(RedValue::from_int(28).0));

    let p2 =
        load_ruby_file_with_pkgs(&sys, &app_path, &[pkg_v2], CoatQuality::Sealed).expect("load v2");
    assert_eq!(p2.entry_slot, p1.entry_slot);
    let r2 = run_ruby_main(
        &sys,
        &p2,
        DetachedValue::Imm(RedValue::from_int(4).0),
        Duration::from_secs(2),
    )
    .expect("run v2");
    assert_eq!(r2, DetachedValue::Imm(RedValue::from_int(208).0));
}

#[test]
fn cli_red_pack_and_red_run_with_pkg() {
    let tmp = TempDir::new("cli_pkg");
    let lib_rb = tmp.path("mathlib.rb");
    let lib_pkg = tmp.path("mathlib.red.pkg");
    let app_rb = tmp.path("main.rb");
    let slab = tmp.path("main.red.dust");

    fs::write(&lib_rb, "def triple(x)\n  x * 3\nend\n").expect("write lib");
    fs::write(&app_rb, "triple(14)\n").expect("write app");

    let bin = env!("CARGO_BIN_EXE_red");
    let pack_out = Command::new(bin)
        .args([
            "pack",
            "--name",
            "mathlib",
            "-o",
            lib_pkg.to_str().unwrap(),
            lib_rb.to_str().unwrap(),
        ])
        .output()
        .expect("run red pack");
    assert!(
        pack_out.status.success(),
        "red pack failed: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );
    assert!(pack_ruby_file(&lib_rb, "mathlib").is_ok());

    let run_out = Command::new(bin)
        .args([
            "run",
            "--slab",
            slab.to_str().unwrap(),
            "--pkg",
            lib_pkg.to_str().unwrap(),
            app_rb.to_str().unwrap(),
        ])
        .output()
        .expect("run red run --pkg");
    assert!(
        run_out.status.success(),
        "red run --pkg failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "42");
}

#[test]
fn hot_reload_with_linked_pkg_keeps_bindings_and_skips_unchanged_boot() {
    let tmp = TempDir::new("pkg_watch_reload");
    let lib_rb = tmp.path("util.rb");
    let app_rb = tmp.path("app.rb");
    let slab = tmp.path("app.red.dust");

    fs::write(
        &lib_rb,
        r#"
module Demo
  class Adder
    def initialize(base)
      @base = base
    end

    def add(x)
      @base + x
    end
  end
end

def double_val(x)
  x * 2
end
"#,
    )
    .expect("write lib");

    let pkg = pack_ruby_file(&lib_rb, "demo_util").expect("pack lib");
    fs::write(
        &app_rb,
        r#"
def main(state, msg)
  a = Demo::Adder.new(10)
  a.add(double_val(msg))
end
"#,
    )
    .expect("write app v1");

    {
        let sys = ActorSystem::open(&slab, 64, 256 * 1024, 2, 1000).expect("open cold");
        let p1 = red_compiler::load_ruby_file_with_pkgs(
            &sys,
            &app_rb,
            &[pkg.clone()],
            CoatQuality::Sealed,
        )
        .expect("load v1");
        assert!(p1.cold_compiled > 0);
        let r1 = run_ruby_main(
            &sys,
            &p1,
            DetachedValue::Imm(RedValue::from_int(5).0),
            Duration::from_secs(2),
        )
        .expect("run v1");
        assert_eq!(r1, DetachedValue::Imm(RedValue::from_int(20).0));

        // Unchanged poll must return Ok(None) without recompiling.
        assert!(red_compiler::reload_ruby_file_if_changed_with_pkgs(
            &sys,
            &app_rb,
            &[pkg.clone()],
            CoatQuality::Sealed
        )
        .expect("poll unchanged")
        .is_none());

        // Edit app to change multiplier/base while keeping pkg class & fn calls.
        std::thread::sleep(Duration::from_millis(15));
        fs::write(
            &app_rb,
            r#"
def main(state, msg)
  a = Demo::Adder.new(100)
  a.add(double_val(msg))
end
"#,
        )
        .expect("write app v2");

        let p2 = red_compiler::reload_ruby_file_if_changed_with_pkgs(
            &sys,
            &app_rb,
            &[pkg.clone()],
            CoatQuality::Sealed,
        )
        .expect("reload v2")
        .expect("should reload changed app");
        assert_eq!(p2.entry_slot, p1.entry_slot);
        let r2 = run_ruby_main(
            &sys,
            &p2,
            DetachedValue::Imm(RedValue::from_int(5).0),
            Duration::from_secs(2),
        )
        .expect("run v2");
        assert_eq!(r2, DetachedValue::Imm(RedValue::from_int(110).0));
    }

    // Reopen fresh ActorSystem on the same slab: warm load skips re-parsing completely.
    {
        let sys = ActorSystem::open(&slab, 64, 256 * 1024, 2, 1000).expect("open warm");
        let p_warm =
            red_compiler::load_ruby_file_with_pkgs(&sys, &app_rb, &[pkg], CoatQuality::Sealed)
                .expect("warm load");
        assert_eq!(p_warm.cold_compiled, 0);
        assert!(p_warm.warm_hits > 0);
        let r_warm = run_ruby_main(
            &sys,
            &p_warm,
            DetachedValue::Imm(RedValue::from_int(5).0),
            Duration::from_secs(2),
        )
        .expect("run warm");
        assert_eq!(r_warm, DetachedValue::Imm(RedValue::from_int(110).0));
    }
}
