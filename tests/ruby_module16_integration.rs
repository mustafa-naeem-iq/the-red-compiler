use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorId, ActorStatus, ActorSystem,
    CoatQuality, DetachedValue, ExitReason, RedValue, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m16_{}_{}_{}", name, std::process::id(), id));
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
fn test_multi_arg_defaults_and_postfix_case_break_next() {
    let dir = TempDir::new("syntax");
    let slab = dir.0.join("syntax.red.dust");
    let src = r#"
def compute(a, b, c = 10, d = b + c)
  res = a + b + c + d
  res
end

class Calc
  def initialize(base, factor = 2, offset = 3)
    @base = base
    @factor = factor
    @offset = offset
  end

  def apply(x, y, z = 5)
    @base + (x * @factor) + y + z + @offset
  end
end

def main(state, msg)
  c1 = compute(1, 2)            # 1 + 2 + 10 + 12 = 25
  c2 = compute(1, 2, 3, 4)      # 10
  calc = Calc.new(100)
  v1 = calc.apply(3, 4)         # 100 + 6 + 4 + 5 + 3 = 118
  v2 = Calc.new(10, 3, 1).apply(2, 5, 6) # 10 + 6 + 5 + 6 + 1 = 28

  # Postfix if / unless
  flag = 0
  flag += 7 if c1 == 25
  flag += 100 if c2 == 999
  flag += 13 unless c2 != 10

  # case / when / else including multi-pattern
  tag = 0
  [1, 2, 5, 99].each do |item|
    case item
    when 1, 2
      tag += 10
    when 5
      tag += 100
    else
      tag += 1
    end
  end

  # while with next and break
  i = 0
  sum_w = 0
  while i < 10
    i += 1
    next if i == 2 || i == 4
    break if i > 6
    sum_w += i
  end
  # sum_w = 1 + 3 + 5 + 6 = 15

  # block .each with next and break + symbol-key hash literals
  sum_e = 0
  [10, 20, 30, 40, 50].each do |x|
    next if x == 20
    break if x == 40
    sum_e += x
  end
  # sum_e = 10 + 30 = 40

  h = { name: "red", count: 42 }
  [c1, c2, v1, v2, flag, tag, sum_w, sum_e, h[:name], h[:count]]
end
"#;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    let expected = vec![
        DetachedValue::Imm(RedValue::from_int(25).0),
        DetachedValue::Imm(RedValue::from_int(10).0),
        DetachedValue::Imm(RedValue::from_int(118).0),
        DetachedValue::Imm(RedValue::from_int(28).0),
        DetachedValue::Imm(RedValue::from_int(20).0),
        DetachedValue::Imm(RedValue::from_int(121).0),
        DetachedValue::Imm(RedValue::from_int(15).0),
        DetachedValue::Imm(RedValue::from_int(40).0),
        DetachedValue::Str("red".into()),
        DetachedValue::Imm(RedValue::from_int(42).0),
    ];
    assert_eq!(items, expected);
}

#[test]
fn test_polymorphic_oop_inheritance_and_module_mixins() {
    let dir = TempDir::new("oop");
    let slab = dir.0.join("oop.red.dust");
    let src = r#"
module TagSupport
  def tag_str
    "[tag:" + speak + "]"
  end

  def kind_label
    "from_module"
  end
end

class Animal
  def initialize(name)
    @name = name
  end

  def speak
    "..."
  end

  def kind_label
    "from_animal"
  end

  # Template method calling self.speak polymorphically
  def announce(prefix)
    prefix + @name + ":" + speak
  end
end

class Dog < Animal
  include TagSupport

  def speak
    "woof"
  end
end

class Cat < Animal
  include TagSupport

  def speak
    "meow"
  end

  # Class method overrides included module method
  def kind_label
    "from_cat"
  end
end

def call_speak(a)
  a.speak
end

def make_pet(kind)
  if kind == :dog
    p = Dog.new("Rex")
  else
    p = Cat.new("Mittens")
  end
  # Branch-assigned variable requires dynamic OBJ_CLASS dispatch
  p.announce("hi ") + "|" + p.kind_label + "|" + p.tag_str
end

def main(state, msg)
  pets = [Dog.new("A"), Cat.new("B")]
  sounds = []
  pets.each do |pet|
    sounds << call_speak(pet)
    sounds << pet.announce("")
  end
  [make_pet(:dog), make_pet(:cat), sounds]
end
"#;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(
        items,
        vec![
            DetachedValue::Str("hi Rex:woof|from_module|[tag:woof]".into()),
            DetachedValue::Str("hi Mittens:meow|from_cat|[tag:meow]".into()),
            DetachedValue::Array(vec![
                DetachedValue::Str("woof".into()),
                DetachedValue::Str("A:woof".into()),
                DetachedValue::Str("meow".into()),
                DetachedValue::Str("B:meow".into()),
            ]),
        ]
    );
}

#[test]
fn test_begin_rescue_ensure_and_uncaught_raise_crashes_actor() {
    let dir = TempDir::new("exc");
    let slab = dir.0.join("exc.red.dust");
    let src = r#"
def level3(should_fail)
  raise "deep_boom" if should_fail
  "ok"
end

def level2(should_fail)
  x = level3(should_fail)
  "wrapped:" + x
end

def safe_call(should_fail)
  log = []
  res = begin
    log << "try"
    v = level2(should_fail)
    log << "after"
    v
  rescue => err
    log << ("caught:" + err)
    "fallback"
  ensure
    log << "ensure"
  end
  [res, log]
end

def crashing_worker(state, msg)
  if msg == :boom
    raise "uncaught_fatal"
  end
  state + 1
end

def main(state, msg)
  r_ok = safe_call(false)
  r_err = safe_call(true)

  sup = spawn_supervised(:crashing_worker, 10, 1)
  send(sup, :ok1)
  send(sup, :boom)
  [r_ok, r_err, sup]
end
"#;

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0],
        DetachedValue::Array(vec![
            DetachedValue::Str("wrapped:ok".into()),
            DetachedValue::Array(vec![
                DetachedValue::Str("try".into()),
                DetachedValue::Str("after".into()),
                DetachedValue::Str("ensure".into()),
            ]),
        ])
    );
    assert_eq!(
        items[1],
        DetachedValue::Array(vec![
            DetachedValue::Str("fallback".into()),
            DetachedValue::Array(vec![
                DetachedValue::Str("try".into()),
                DetachedValue::Str("caught:deep_boom".into()),
                DetachedValue::Str("ensure".into()),
            ]),
        ])
    );

    let DetachedValue::Imm(sup_raw) = items[2] else {
        panic!("expected pid");
    };
    let sup_pid = ActorId(RedValue(sup_raw).as_pid().expect("pid"));
    // First crash triggered supervisor restart back to init_state (10).
    assert_eq!(
        sys.actor_detached_state(sup_pid),
        Some(DetachedValue::Imm(RedValue::from_int(10).0))
    );
    // Second crash exceeds max_restarts=1 -> Dead(Crashed(-20)).
    assert!(sys.send_detached(
        ActorId(0),
        sup_pid,
        DetachedValue::Imm(RedValue::from_symbol(intern_symbol("boom")).0)
    ));
    assert!(sys.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        sys.actor_status(sup_pid),
        Some(ActorStatus::Dead(ExitReason::Crashed(-20)))
    );
}

#[test]
fn test_stdlib_string_array_hash_and_json_rest_sqlite_actor() {
    let dir = TempDir::new("json_rest");
    let slab = dir.0.join("json_rest.red.dust");
    let db_path = dir.0.join("rest.sqlite3");
    let db_str = db_path.to_string_lossy().replace('\\', "\\\\");

    let src = format!(
        r#"
def test_stdlib
  parts = "  alpha, beta, gamma  ".strip.split(", ")
  joined = parts.join("-")
  sw = "red-compiler".start_with?("red")
  ew = "red-compiler".end_with?("compiler")
  rep = "foo bar foo".gsub("foo", "baz")
  i_val = "42".to_i
  f_val = "3.5".to_f

  h = {{ a: 1, b: 2, c: 3 }}
  deleted = h.delete(:b)
  ks = h.keys.length
  vs = h.values.length
  hk_a = h.has_key?(:a)
  hk_b = h.key?(:b)
  em_str = "".empty?
  em_arr = [].empty?
  em_h = h.empty?

  parsed = JSON.parse("{{\"msg\":\"hello\",\"nums\":[1,2,3],\"ok\":true}}")
  gen = JSON.generate({{ status: "ok", val: parsed["nums"][1] }})
  [joined, sw, ew, rep, i_val, f_val, deleted, ks, vs, hk_a, hk_b, em_str, em_arr, em_h, parsed["msg"], gen]
end

def on_conn(state, msg)
  if msg.nil?
    tcp_close(state)
    return 0
  end
  req = http_parse_request(msg)
  path = req["path"]
  if req["method"] == "POST" && path == "/tasks"
    data = JSON.parse(req["body"])
    nif_call("sqlite_exec", [1, "INSERT INTO tasks (title) VALUES ('" + data["title"].gsub("'", "''") + "');"])
    body = JSON.generate({{ created: true, title: data["title"] }})
    resp = "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: " + body.length.to_s + "\r\nConnection: close\r\n\r\n" + body
    tcp_write(state, resp)
    tcp_close(state)
    return 0
  end
  if req["method"] == "GET" && path == "/tasks"
    rows = nif_call("sqlite_query", [1, "SELECT id, title FROM tasks ORDER BY id ASC;"])
    body = JSON.generate(rows)
    resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + body.length.to_s + "\r\nConnection: close\r\n\r\n" + body
    tcp_write(state, resp)
    tcp_close(state)
    return 0
  end
  tcp_write(state, "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found")
  tcp_close(state)
  0
end

def main(state, msg)
  std_res = test_stdlib
  db = nif_call("sqlite_open", ["{db_str}"])
  nif_call("sqlite_exec", [db, "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT);"])
  sock = tcp_listen(0, :on_conn)
  port = tcp_local_port(sock)
  [std_res, port]
end
"#
    );

    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(3),
    )
    .expect("run");

    let DetachedValue::Array(top) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(top.len(), 2);

    let DetachedValue::Array(std_res) = &top[0] else {
        panic!("expected std_res array");
    };
    assert_eq!(std_res[0], DetachedValue::Str("alpha-beta-gamma".into()));
    assert_eq!(std_res[1], DetachedValue::Imm(red_compiler::RED_TRUE));
    assert_eq!(std_res[2], DetachedValue::Imm(red_compiler::RED_TRUE));
    assert_eq!(std_res[3], DetachedValue::Str("baz bar baz".into()));
    assert_eq!(std_res[4], DetachedValue::Imm(RedValue::from_int(42).0));
    let DetachedValue::Float(fv) = std_res[5] else {
        panic!("expected float");
    };
    assert!((fv - 3.5).abs() < 1e-9);
    assert_eq!(std_res[6], DetachedValue::Imm(RedValue::from_int(2).0));
    assert_eq!(std_res[7], DetachedValue::Imm(RedValue::from_int(2).0));
    assert_eq!(std_res[8], DetachedValue::Imm(RedValue::from_int(2).0));
    assert_eq!(std_res[9], DetachedValue::Imm(red_compiler::RED_TRUE));
    assert_eq!(std_res[10], DetachedValue::Imm(red_compiler::RED_FALSE));
    assert_eq!(std_res[11], DetachedValue::Imm(red_compiler::RED_TRUE));
    assert_eq!(std_res[12], DetachedValue::Imm(red_compiler::RED_TRUE));
    assert_eq!(std_res[13], DetachedValue::Imm(red_compiler::RED_FALSE));
    assert_eq!(std_res[14], DetachedValue::Str("hello".into()));
    assert_eq!(
        std_res[15],
        DetachedValue::Str(r#"{"status":"ok","val":2}"#.into())
    );

    let DetachedValue::Imm(port_raw) = top[1] else {
        panic!("expected port int");
    };
    let port = RedValue(port_raw).as_int().expect("port") as u16;
    let addr = format!("127.0.0.1:{port}");

    // POST /tasks?foo=1
    let mut s1 = TcpStream::connect(&addr).expect("connect post");
    s1.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let payload = r#"{"title":"ship module 16"}"#;
    let post_req = format!(
        "POST /tasks?source=test HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        payload.len(),
        payload
    );
    s1.write_all(post_req.as_bytes()).expect("write post");
    let mut post_resp = String::new();
    s1.read_to_string(&mut post_resp).expect("read post");
    assert!(
        post_resp.contains("201 Created")
            && post_resp.contains(r#""created":true"#)
            && post_resp.contains(r#""title":"ship module 16""#),
        "unexpected POST response: {post_resp}"
    );

    // GET /tasks
    let mut s2 = TcpStream::connect(&addr).expect("connect get");
    s2.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s2.write_all(b"GET /tasks HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .expect("write get");
    let mut get_resp = String::new();
    s2.read_to_string(&mut get_resp).expect("read get");
    assert!(
        get_resp.contains("200 OK") && get_resp.contains(r#"[{"id":1,"title":"ship module 16"}]"#),
        "unexpected GET response: {get_resp}"
    );
}

#[test]
fn test_cross_process_red_build_warm_reload_with_json_and_http() {
    let dir = TempDir::new("warm_cli");
    let script = dir.0.join("app.rb");
    let slab = dir.0.join("app.red.dust");
    let src = r#"
def handle(raw)
  req = http_parse_request(raw)
  parts = " a, b ".strip.split(",")
  JSON.generate({ path: req["path"], item: parts.join("|") })
end

def main(state, msg)
  handle("GET /ping?ok=1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
end
"#;
    std::fs::write(&script, src).expect("write script");

    let red_bin = env!("CARGO_BIN_EXE_red");
    let out1 = std::process::Command::new(red_bin)
        .args(["build", "--slab"])
        .arg(&slab)
        .arg(&script)
        .output()
        .expect("run red build");
    assert!(
        out1.status.success(),
        "red build failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    assert!(stderr1.contains("cold=2 warm=0"), "stderr1={stderr1}");

    let out2 = std::process::Command::new(red_bin)
        .args(["run", "--slab"])
        .arg(&slab)
        .arg(&script)
        .output()
        .expect("run red run warm");
    assert!(
        out2.status.success(),
        "red run failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stderr2.contains("cold=0 warm=2"), "stderr2={stderr2}");
    assert_eq!(stdout2.trim(), r#"{"path":"/ping","item":"a| b"}"#);
}
