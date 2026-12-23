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

#[test]
fn stdlib_wave3_pure_ruby_helpers_and_warm_reload() {
    let tmp = TempDir::new("wave3_helpers");
    let stdlib_entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stdlib/stdlib.rb");
    let stdlib_pkg_path = tmp.path("stdlib.red.pkg");
    let app_path = tmp.path("app.rb");
    let slab_path = tmp.path("app.rb.red.dust");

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

    let app_src = r#"
def cast_echo_worker(state, msg)
  tag = msg[0]
  if tag == :ping
    reply_to = msg[1]
    payload = msg[2]
    Red::Actor.reply(reply_to, :pong, payload + 10)
    return state
  end
  if tag == :remember
    return msg[1]
  end
  if tag == :cast
    return msg[1]
  end
  if tag == :get
    reply_to = msg[1]
    Red::Actor.reply(reply_to, :got, state)
    return state
  end
  state
end

def main(state, msg)
  # Core flat helpers
  rep = red_str_repeat("ab", 3)
  rep_zero = red_str_repeat("ab", 0)
  rj1 = red_str_rjust("7", 4, "0")
  rj2 = red_str_rjust("hi", 5)
  rj3 = red_str_rjust("x", 6, "ab")
  rj_long = red_str_rjust("hello", 3, "0")
  uniq = red_arr_uniq([3, 1, 3, 2, 1, "a", "a"])
  chunks = red_arr_chunk([1, 2, 3, 4, 5], 2)
  flat = red_arr_flatten_one([1, [2, [3]], 4, []])
  picked = red_map_pick({"a" => 1, "b" => 2, "c" => 3}, ["a", "c", "z"])
  omitted = red_map_omit({"a" => 1, "b" => 2, "c" => 3}, ["b"])

  # Red::Core module wrappers
  c_rep = Red::Core.str_repeat("-", 4)
  c_rj = Red::Core.str_rjust("9", 3, "0")
  c_uniq = Red::Core.arr_uniq([2, 2, 5])
  c_chunk = Red::Core.arr_chunk([10, 20, 30], 2)
  c_flat = Red::Core.arr_flatten_one([[1, 2], 3])
  c_pick = Red::Core.map_pick({"x" => 10, "y" => 20}, ["y"])
  c_omit = Red::Core.map_omit({"x" => 10, "y" => 20}, ["x"])

  # Red::Actor.call & Red::Actor.cast (both 3-arg tagged and 2-arg legacy)
  w = spawn(:cast_echo_worker, 0)
  Red::Actor.call(w, :ping, 32, 2000)
  pong = receive(:pong, 2000)

  Red::Actor.cast(w, :remember, 77)
  Red::Actor.call(w, :get, 0, 2000)
  got1 = receive(:got, 2000)

  Red::Actor.cast(w, 99)
  Red::Actor.call(w, :get, 0, 2000)
  got2 = receive(:got, 2000)

  # Red::Web::Router#query_string & #header_value
  router = Red::Web::Router.new("/api")
  req = "GET /api/items?page=2&next=?home HTTP/1.1\r\nHost: localhost:8080\r\nX-Custom :  hello  \r\n\r\nHost: spoofed\r\n"
  req_no_q = "GET /api/health HTTP/1.1\r\nAccept: text/plain\r\n\r\n"
  qs1 = router.query_string(req)
  qs2 = router.query_string(req_no_q)
  h_host = router.header_value(req, "Host")
  h_custom = router.header_value(req, "X-Custom")
  h_miss = router.header_value(req, "X-Missing")

  [
    rep, rep_zero, rj1, rj2, rj3, rj_long,
    uniq, chunks, flat,
    picked["a"], picked["c"], picked.has_key?("b"), picked.has_key?("z"),
    omitted["a"], omitted["c"], omitted.has_key?("b"),
    c_rep, c_rj, c_uniq, c_chunk, c_flat, c_pick["y"], c_omit["y"], c_omit.has_key?("x"),
    pong[1], got1[1], got2[1],
    qs1, qs2, h_host, h_custom, h_miss.nil?
  ]
end
"#;
    fs::write(&app_path, app_src).expect("write app");

    let expected = DetachedValue::Array(vec![
        DetachedValue::Str("ababab".to_string()),
        DetachedValue::Str("".to_string()),
        DetachedValue::Str("0007".to_string()),
        DetachedValue::Str("   hi".to_string()),
        DetachedValue::Str("ababax".to_string()),
        DetachedValue::Str("hello".to_string()),
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(3).0),
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Str("a".to_string()),
        ]),
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(1).0),
                DetachedValue::Imm(RedValue::from_int(2).0),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(3).0),
                DetachedValue::Imm(RedValue::from_int(4).0),
            ]),
            DetachedValue::Array(vec![DetachedValue::Imm(RedValue::from_int(5).0)]),
        ]),
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Array(vec![DetachedValue::Imm(RedValue::from_int(3).0)]),
            DetachedValue::Imm(RedValue::from_int(4).0),
        ]),
        DetachedValue::Imm(RedValue::from_int(1).0),
        DetachedValue::Imm(RedValue::from_int(3).0),
        DetachedValue::Imm(RedValue::from_bool(false).0),
        DetachedValue::Imm(RedValue::from_bool(false).0),
        DetachedValue::Imm(RedValue::from_int(1).0),
        DetachedValue::Imm(RedValue::from_int(3).0),
        DetachedValue::Imm(RedValue::from_bool(false).0),
        DetachedValue::Str("----".to_string()),
        DetachedValue::Str("009".to_string()),
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Imm(RedValue::from_int(5).0),
        ]),
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(10).0),
                DetachedValue::Imm(RedValue::from_int(20).0),
            ]),
            DetachedValue::Array(vec![DetachedValue::Imm(RedValue::from_int(30).0)]),
        ]),
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(1).0),
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Imm(RedValue::from_int(3).0),
        ]),
        DetachedValue::Imm(RedValue::from_int(20).0),
        DetachedValue::Imm(RedValue::from_int(20).0),
        DetachedValue::Imm(RedValue::from_bool(false).0),
        DetachedValue::Imm(RedValue::from_int(42).0),
        DetachedValue::Imm(RedValue::from_int(77).0),
        DetachedValue::Imm(RedValue::from_int(99).0),
        DetachedValue::Str("page=2&next=?home".to_string()),
        DetachedValue::Str("".to_string()),
        DetachedValue::Str("localhost:8080".to_string()),
        DetachedValue::Str("hello".to_string()),
        DetachedValue::Imm(RedValue::from_bool(true).0),
    ]);

    // Cold run
    {
        let sys = ActorSystem::open(&slab_path, 128, 1024 * 1024, 2, 2000).expect("open cold");
        let prog = load_ruby_file_with_pkgs(&sys, &app_path, &[pkg.clone()], CoatQuality::Sealed)
            .expect("load cold");
        let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(3))
            .expect("run cold");
        assert_eq!(out, expected);
    }

    // Warm reload from red.dust
    {
        let sys = ActorSystem::open(&slab_path, 128, 1024 * 1024, 2, 2000).expect("open warm");
        let prog = load_ruby_file_with_pkgs(&sys, &app_path, &[pkg], CoatQuality::Sealed)
            .expect("load warm");
        let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(3))
            .expect("run warm");
        assert_eq!(out, expected);
    }
}
