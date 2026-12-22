use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_file_with_pkgs, pack_ruby_file, run_ruby_main, ActorSystem, CoatQuality,
    DetachedValue, RedPkg, RedValue, RED_NIL,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "red_stdlib_pkg_{name}_{}_{}",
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
fn stdlib_packs_to_portable_pkg_and_powers_core_ffi_db_web_actors() {
    let tmp = TempDir::new("e2e");
    let stdlib_entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stdlib/stdlib.rb");
    let stdlib_pkg_path = tmp.path("stdlib.red.pkg");
    let db_path = tmp.path("app.db");
    let app_path = tmp.path("app.rb");
    let slab_path = tmp.path("app.rb.red.dust");

    // Pack via the real `red pack` CLI.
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
        .expect("run red pack stdlib");
    assert!(
        pack_out.status.success(),
        "red pack stdlib failed: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );
    let pkg = RedPkg::load(&stdlib_pkg_path).expect("load stdlib.red.pkg");
    assert_eq!(pkg.name, "stdlib");
    assert!(pkg.functions.len() >= 25);

    let db_str = db_path.to_string_lossy();
    let app_src = format!(
        r#"
def echo_worker(state, msg)
  tag = msg[0]
  reply_to = msg[1]
  payload = msg[2]
  red_actor_reply(reply_to, tag, payload + 1)
  state
end

def main(state, msg)
  # Core helpers
  r = red_ok(red_clamp(red_sum([10, 20, 30]), 0, 50))
  v = red_unwrap_or(r, -1)
  blank = red_str_blank?("   \t ")

  # Universal FFI wrapper
  libc = red_ffi_open("")
  abs_sym = red_ffi_sym(libc, "abs")
  abs_val = red_ffi_call(abs_sym, :i32, [:i32], [-7])

  # DB helpers (SQLite over Dirty-I/O)
  db = red_db_open("{db_str}")
  red_db_exec(db, "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);")
  red_db_exec(db, "INSERT INTO items (id, name) VALUES (1, 'redstone');")
  row = red_db_query_one(db, "SELECT id, name FROM items WHERE id = 1;")
  red_db_close(db)

  # Web helpers
  req = "GET /items?limit=10 HTTP/1.1\r\nHost: localhost\r\n\r\n"
  matched = red_http_route_match(req, "GET", "/items")
  path = red_http_request_path(req)
  json_resp = red_http_json(200, "OK", {{"ok" => true, "name" => row["name"]}})

  # Actor helpers (cross-actor call/reply)
  w = spawn(:echo_worker, 0)
  red_actor_send_with_reply(w, :ping, 41)
  ack = receive(:ping)

  [v, blank, abs_val, row["name"], matched, path, json_resp.include?("redstone"), ack[1]]
end
"#
    );
    fs::write(&app_path, &app_src).expect("write app");

    let sys = ActorSystem::open(&slab_path, 128, 1024 * 1024, 2, 2000).expect("open");
    let prog = load_ruby_file_with_pkgs(&sys, &app_path, &[pkg], CoatQuality::Sealed)
        .expect("load app with stdlib.red.pkg");

    // Verify immutable stdlib.red.pkg is excluded from manifest.files (--watch ignores it).
    let manifest = sys.manifest().expect("manifest");
    assert_eq!(manifest.files.len(), 1);
    assert!(manifest.files[0].path.ends_with("app.rb"));

    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(3))
        .expect("run app");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(50).0),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_int(7).0),
            DetachedValue::Str("redstone".to_string()),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Str("/items?limit=10".to_string()),
            DetachedValue::Imm(RedValue::from_bool(true).0),
            DetachedValue::Imm(RedValue::from_int(42).0),
        ])
    );

    // Direct library packer sanity check.
    assert!(pack_ruby_file(&stdlib_entry, "stdlib").is_ok());
}
