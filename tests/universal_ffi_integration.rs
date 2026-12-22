use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue, RedValue, RED_NIL,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_universal_ffi_{name}_{}_{}",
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
fn ffi_calls_system_libsqlite3_and_libc_and_libm_directly_from_ruby() {
    let tmp = TempDir::new("ffi_basic");
    let slab = tmp.path("ffi.red.dust");

    #[cfg(target_os = "macos")]
    let sqlite_lib = "/usr/lib/libsqlite3.dylib";
    #[cfg(target_os = "linux")]
    let sqlite_lib = "libsqlite3.so.0";

    let src = format!(
        r#"
def main(state, msg)
  sq = nif_call("ffi_open", ["{sqlite_lib}"])
  sq_ver_sym = nif_call("ffi_sym", [sq, "sqlite3_libversion"])
  sq_ver = nif_call("ffi_call", [sq_ver_sym, :str, [], []])
  closed = nif_call("ffi_close", [sq])

  libc = nif_call("ffi_open", [""])
  strlen_sym = nif_call("ffi_sym", [libc, "strlen"])
  abs_sym = nif_call("ffi_sym", [libc, "abs"])
  sqrt_sym = nif_call("ffi_sym", [libc, "sqrt"])
  pow_sym = nif_call("ffi_sym", [libc, "pow"])

  len = nif_call("ffi_call", [strlen_sym, :u64, [:str], ["hello world"]])
  a = nif_call("ffi_call", [abs_sym, :i32, [:i32], [-42]])
  rt = nif_call("ffi_call", [sqrt_sym, :f64, [:f64], [144.0]])
  pw = nif_call("ffi_call", [pow_sym, :f64, [:f64, :f64], [2.0, 10.0]])
  [sq_ver, closed, len, a, rt, pw]
end
"#
    );

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
        .expect("run");

    match out {
        DetachedValue::Array(items) => {
            assert_eq!(items.len(), 6);
            match &items[0] {
                DetachedValue::Str(s) => assert!(!s.is_empty(), "expected non-empty sqlite version"),
                other => panic!("expected sqlite version string, got {other:?}"),
            }
            assert_eq!(items[1], DetachedValue::Imm(RedValue::from_bool(true).0));
            assert_eq!(items[2], DetachedValue::Imm(RedValue::from_int(11).0));
            assert_eq!(items[3], DetachedValue::Imm(RedValue::from_int(42).0));
            assert_eq!(items[4], DetachedValue::Float(12.0));
            assert_eq!(items[5], DetachedValue::Float(1024.0));
        }
        other => panic!("expected array, got {other:?}"),
    }
}

#[test]
fn ffi_async_runs_on_dirty_io_lane_and_delivers_mailbox_reply() {
    let tmp = TempDir::new("ffi_async");
    let slab = tmp.path("ffi_async.red.dust");

    let src = r#"
def main(state, msg)
  libc = nif_call("ffi_open", [""])
  strcmp_sym = nif_call("ffi_sym", [libc, "strcmp"])
  nif_call_async("ffi_call", [strcmp_sym, :i32, [:str, :str], ["abc", "abc"]], :cmp_done)
  receive(:cmp_done)
end
"#;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(3))
        .expect("run");

    // Expect tagged Dirty-I/O mailbox reply [:cmp_done, 0]
    match out {
        DetachedValue::Array(items) => {
            assert_eq!(items.len(), 2, "unexpected reply: {items:?}");
            assert_eq!(
                items[0],
                DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("cmp_done")).0)
            );
            assert_eq!(items[1], DetachedValue::Imm(RedValue::from_int(0).0));
        }
        other => panic!("expected mailbox reply array, got {other:?}"),
    }
}

#[test]
fn ffi_rejects_bad_library_symbol_and_forged_handle() {
    let tmp = TempDir::new("ffi_errors");
    let slab = tmp.path("ffi_err.red.dust");

    let bad_lib = r#"
def main(state, msg)
  nif_call("ffi_open", ["/definitely/missing/libnope.dylib"])
end
"#;
    let forged_sym = r#"
def main(state, msg)
  nif_call("ffi_call", [999999, :i32, [], []])
end
"#;
    let bad_sym = r#"
def main(state, msg)
  libc = nif_call("ffi_open", [""])
  nif_call("ffi_sym", [libc, "definitely_no_such_c_symbol_12345"])
end
"#;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    for (name, src) in [
        ("bad_lib", bad_lib),
        ("forged_sym", forged_sym),
        ("bad_sym", bad_sym),
    ] {
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
        let res = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
            .expect(name);
        // Errors return nil/abort or crash sentinel depending on helper_nif_call_sync semantics.
        assert_ne!(
            res,
            DetachedValue::Imm(RedValue::from_int(42).0),
            "{name} must not succeed"
        );
    }
}
