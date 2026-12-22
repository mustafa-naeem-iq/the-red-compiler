use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_file_with_pkgs, load_ruby_program, run_ruby_main, ActorSystem, CoatQuality,
    DetachedValue, RedPkg, RedValue, RED_NIL,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_polish_{name}_{}_{}",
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
fn ruby_double_colon_namespaces_classes_inheritance_and_is_a() {
    let tmp = TempDir::new("namespaces");
    let slab = tmp.path("ns.red.dust");

    let src = r##"
module Acme
  module Base
    class Entity
      attr_reader :id
      def initialize(id)
        @id = id
      end
    end
  end
end

class Acme::User < Acme::Base::Entity
  attr_reader :name
  def initialize(id, name)
    super(id)
    @name = name
  end

  def label
    "#{@id}:#{@name}"
  end
end

module Acme::Util
  def self.double(x)
    x * 2
  end
end

def main(state, msg)
  u = Acme::User.new(7, "ada")
  [
    u.label,
    u.is_a?(Acme::User),
    u.is_a?(Acme::Base::Entity),
    Acme::Util.double(21)
  ]
end
"##;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
        .expect("run");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Str("7:ada".to_string()),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_int(42).0),
        ])
    );
}

#[test]
fn red_pkg_exports_namespaced_classes_methods_and_module_singletons() {
    let tmp = TempDir::new("pkg_classes");
    let stdlib_entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stdlib/stdlib.rb");
    let stdlib_pkg_path = tmp.path("stdlib.red.pkg");
    let db_path = tmp.path("ns_app.db");
    let app_path = tmp.path("app.rb");
    let slab_path = tmp.path("app.red.dust");

    let bin = env!("CARGO_BIN_EXE_red");
    let pack_out = Command::new(bin)
        .args([
            "pack",
            "--name",
            "stdlib",
            "-o",
            stdlib_pkg_path.to_str().unwrap(),
            stdlib_entry.to_str().unwrap(),
        ])
        .output()
        .expect("pack stdlib");
    assert!(
        pack_out.status.success(),
        "red pack failed: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );
    let pkg = RedPkg::load(&stdlib_pkg_path).expect("load stdlib.red.pkg");

    let db_str = db_path.to_string_lossy();
    let app_src = format!(
        r#"
def responder(state, msg)
  Red::Actor.reply(msg[1], msg[0], msg[2] * 3)
  state
end

def main(state, msg)
  # Instantiate namespaced class exported from stdlib.red.pkg
  resp = Red::Web::Response.new(200, "OK", "text/plain", "hi")
  http = resp.to_http
  router = Red::Web::Router.new("/api")
  req = "GET /api/items?a=1 HTTP/1.1\r\n\r\n"
  matched = router.matches?(req, "GET", "/items")

  # Call module singleton methods exported from stdlib.red.pkg
  ok_hdr = Red::Web.ok("yo")
  json_hdr = Red::Web.json(200, "OK", {{"v" => 42}})

  # Instantiate Red::DB::Sqlite exported from stdlib.red.pkg
  db = Red::DB::Sqlite.new("{db_str}")
  db.exec("CREATE TABLE kv (k TEXT PRIMARY KEY, v INTEGER);")
  db.exec("INSERT INTO kv (k, v) VALUES ('x', 99);")
  row = db.query_one("SELECT v FROM kv WHERE k = 'x';")
  db.close

  # Call Red::Actor.reply singleton method across actors
  w = spawn(:responder, 0)
  send(w, [:ans, self_pid, 14])
  reply = receive(:ans)

  [
    http.include?("200 OK"),
    resp.status,
    matched,
    ok_hdr.include?("yo"),
    json_hdr.include?("42"),
    row["v"],
    reply[1],
    resp.is_a?(Red::Web::Response)
  ]
end
"#
    );
    fs::write(&app_path, &app_src).expect("write app");

    let sys = ActorSystem::open(&slab_path, 128, 1024 * 1024, 2, 2000).expect("open");
    let prog = load_ruby_file_with_pkgs(&sys, &app_path, &[pkg], CoatQuality::Sealed)
        .expect("load app with stdlib.red.pkg");
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(3))
        .expect("run");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_int(200).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_int(99).0),
            DetachedValue::Imm(RedValue::from_int(42).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
        ])
    );
}

#[test]
fn ffi_supports_mixed_int_float_and_six_arg_c_signatures() {
    let tmp = TempDir::new("ffi_mixed");
    let slab = tmp.path("ffi_mixed.red.dust");
    let cdylib_rs = tmp.path("mix_ext.rs");
    #[cfg(target_os = "macos")]
    let cdylib_out = tmp.path("libmix_ext.dylib");
    #[cfg(target_os = "linux")]
    let cdylib_out = tmp.path("libmix_ext.so");

    fs::write(
        &cdylib_rs,
        r#"
#[no_mangle]
pub extern "C" fn mix6(a: i32, b: f64, c: i64, d: f64, e: u32, f: f64) -> f64 {
    (a as f64) + b + (c as f64) + d + (e as f64) + f
}
"#,
    )
    .expect("write mix_ext.rs");

    let rc = Command::new("rustc")
        .args([
            "--crate-type=cdylib",
            "-O",
            "-o",
            cdylib_out.to_str().unwrap(),
            cdylib_rs.to_str().unwrap(),
        ])
        .status()
        .expect("compile mix_ext cdylib");
    assert!(rc.success(), "rustc failed building mix_ext");

    let lib_str = cdylib_out.to_string_lossy();
    let src = format!(
        r#"
def main(state, msg)
  libc = nif_call("ffi_open", [""])
  ldexp_sym = nif_call("ffi_sym", [libc, "ldexp"])
  strncmp_sym = nif_call("ffi_sym", [libc, "strncmp"])
  r_ldexp = nif_call("ffi_call", [ldexp_sym, :f64, [:f64, :i32], [1.5, 3]])
  r_cmp = nif_call("ffi_call", [strncmp_sym, :i32, [:str, :str, :u64], ["abcdef", "abcxyz", 3]])

  ext = nif_call("ffi_open", ["{lib_str}"])
  mix6_sym = nif_call("ffi_sym", [ext, "mix6"])
  r_mix6 = nif_call("ffi_call", [mix6_sym, :f64, [:i32, :f64, :i64, :f64, :u32, :f64], [1, 2.5, 3, 4.25, 5, 6.25]])
  nif_call("ffi_close", [ext])

  [r_ldexp, r_cmp, r_mix6]
end
"#
    );

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 1000).expect("open");
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(2))
        .expect("run");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Float(12.0),
            DetachedValue::Imm(RedValue::from_int(0).0),
            DetachedValue::Float(22.0),
        ])
    );
}
