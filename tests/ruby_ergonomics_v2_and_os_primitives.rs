use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use red_compiler::regex_engine::{Regex, FLAG_I, FLAG_M};
use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorHeap, ActorSystem, CoatQuality,
    DetachedValue, RedValue, RED_FALSE, RED_NIL, RED_TRUE, RED_TYPE_REGEX,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_erg2_{}_{}_{}", name, std::process::id(), id));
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

fn run_ruby(dir_tag: &str, src: &str) -> DetachedValue {
    let dir = TempDir::new(dir_tag);
    let slab = dir.0.join("erg2.red.dust");
    let sys = ActorSystem::open(&slab, 128, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run")
}

fn int_val(n: i64) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_int(n).0)
}

fn sym_val(s: &str) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_symbol(intern_symbol(s)).0)
}

fn str_val(s: &str) -> DetachedValue {
    DetachedValue::Str(s.to_string())
}

#[test]
fn test_regex_engine_features_and_dos_guard() {
    let re = Regex::compile(r"^(?:foo|bar)-(\d+)(?:\s+(\w+))?$", FLAG_I).expect("compile");
    let m = re.find("BAR-42 world").expect("find").expect("match");
    assert_eq!(m.full, (0, 12));
    assert_eq!(m.captures, vec![Some((4, 6)), Some((7, 12))]);

    let m2 = re.find("foo-7").expect("find").expect("match");
    assert_eq!(m2.captures, vec![Some((4, 5)), None]);

    // Dotall /m flag + ^/$ line anchors
    let dot_no_m = Regex::compile("a.b", 0).expect("compile");
    assert!(dot_no_m.find("a\nb").unwrap().is_none());
    let dot_m = Regex::compile("a.b", FLAG_M).expect("compile");
    assert_eq!(dot_m.find("a\nb").unwrap().unwrap().full, (0, 3));

    // Character classes, negated classes, lazy quantifiers, {m,n}
    let tag = Regex::compile(r"<([a-z]+)>.*?</[a-z]+>", 0).expect("compile");
    let mt = tag.find("<b>one</b><i>two</i>").unwrap().unwrap();
    assert_eq!(&"<b>one</b><i>two</i>"[mt.full.0..mt.full.1], "<b>one</b>");
    assert_eq!(mt.captures[0], Some((1, 2)));

    let neg = Regex::compile(r"[^0-9]{2,4}", 0).expect("compile");
    let mn = neg.find("123abcd45").unwrap().unwrap();
    assert_eq!(&"123abcd45"[mn.full.0..mn.full.1], "abcd");

    // Backtracking DoS step guard must terminate with Err rather than hang
    let evil = Regex::compile(r"^(a+)+$", 0).expect("compile");
    let err = evil.find(&format!("{}!", "a".repeat(28)));
    assert!(err.is_err(), "expected step limit error, got {err:?}");
}

#[test]
fn test_regex_heap_gc_survival_and_ruby_semantics() {
    // Direct ActorHeap GC survival + equality + class + type_of
    let mut heap = ActorHeap::new();
    let garbage = heap.alloc_str("garbage".to_string()).unwrap();
    let re1 = heap.alloc_regex(r"\d+".to_string(), FLAG_I).unwrap();
    let re2 = heap.alloc_regex(r"\d+".to_string(), FLAG_I).unwrap();
    assert_eq!(heap.type_of(re1), RED_TYPE_REGEX);
    assert_eq!(heap.ruby_class_sym(re1), intern_symbol("Regexp"));
    assert!(heap.values_equal(re1, re2));
    let _ = garbage;
    let mut roots = [re1];
    let reclaimed = heap.collect_garbage_roots(&mut roots);
    assert!(reclaimed >= 2);
    assert_eq!(heap.type_of(roots[0]), RED_TYPE_REGEX);
    assert_eq!(heap.format_value(roots[0]), r"/\d+/i");
    let det = heap.detach(roots[0]).unwrap();
    let reattached = heap.attach(det).unwrap();
    assert!(heap.values_equal(roots[0], reattached));

    let src = r#"
def ten
  10
end

def main(_state, _msg)
  re = /(\w+)=(\d+)/i
  cls = re.class
  isa = re.is_a?(Regexp)
  src_s = re.source
  ts = re.to_s
  eq = (/abc/i == /abc/i)
  neq = (/abc/i == /abc/)

  idx1 = "foo BAR=42 baz" =~ re
  idx2 = re =~ "foo BAR=42 baz"
  miss_idx = "nope" =~ re
  nm1 = "nope" !~ re
  nm2 = "BAR=42" !~ re

  caps = "x key=99 y".match(re)
  caps_rev = re.match("x key=99 y")
  mb_t = "key=99".match?(re)
  mb_f = re.match?("nope")
  opt = "ab".match(/(a)(z)?/)

  scanned = "a1 b2 c3".scan(/\d+/)
  scanned_caps = "k1=10 k2=20".scan(/(\w+)=(\d+)/)

  s1 = "foo 12 bar 34".sub(/\d+/, "X")
  s2 = "foo 12 bar 34".gsub(/\d+/, "X")
  s3 = "a-b-a".gsub("a", "Z")
  s4 = "a-b-a".sub("a", "Z")

  c = case "ERR-404"
      when /^OK-\d+$/ then :ok
      when /^ERR-(\d+)$/ then :err
      else :other
      end

  # Division vs regex disambiguation
  a = 20
  b = 4
  arr = [16, 2]
  d1 = a / b
  d2 = a / 2
  d3 = arr[0] / 2
  d4 = ten() / 2
  d5 = 10.0 / 2.0

  # Regex with escaped slash and slash inside character class
  slash_re = /a\/b[\/c]/
  slash_ok = "a/bc".match?(slash_re)

  [cls, isa, src_s, ts, eq, neq, idx1, idx2, miss_idx, nm1, nm2,
   caps, caps_rev, mb_t, mb_f, opt, scanned, scanned_caps,
   s1, s2, s3, s4, c, d1, d2, d3, d4, d5, slash_ok]
end
"#;
    let res = run_ruby("regex_ruby", src);
    let DetachedValue::Array(items) = res else {
        panic!("expected array, got {res:?}");
    };
    assert_eq!(items[0], sym_val("Regexp"));
    assert_eq!(items[1], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[2], str_val(r"(\w+)=(\d+)"));
    assert_eq!(items[3], str_val(r"/(\w+)=(\d+)/i"));
    assert_eq!(items[4], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[5], DetachedValue::Imm(RED_FALSE));
    assert_eq!(items[6], int_val(4));
    assert_eq!(items[7], int_val(4));
    assert_eq!(items[8], DetachedValue::Imm(RED_NIL));
    assert_eq!(items[9], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[10], DetachedValue::Imm(RED_FALSE));
    assert_eq!(
        items[11],
        DetachedValue::Array(vec![str_val("key=99"), str_val("key"), str_val("99")])
    );
    assert_eq!(items[12], items[11]);
    assert_eq!(items[13], DetachedValue::Imm(RED_TRUE));
    assert_eq!(items[14], DetachedValue::Imm(RED_FALSE));
    assert_eq!(
        items[15],
        DetachedValue::Array(vec![str_val("a"), str_val("a"), DetachedValue::Imm(RED_NIL)])
    );
    assert_eq!(
        items[16],
        DetachedValue::Array(vec![str_val("1"), str_val("2"), str_val("3")])
    );
    assert_eq!(
        items[17],
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![str_val("k1"), str_val("10")]),
            DetachedValue::Array(vec![str_val("k2"), str_val("20")]),
        ])
    );
    assert_eq!(items[18], str_val("foo X bar 34"));
    assert_eq!(items[19], str_val("foo X bar X"));
    assert_eq!(items[20], str_val("Z-b-Z"));
    assert_eq!(items[21], str_val("Z-b-a"));
    assert_eq!(items[22], sym_val("err"));
    assert_eq!(items[23], int_val(5));
    assert_eq!(items[24], int_val(10));
    assert_eq!(items[25], int_val(8));
    assert_eq!(items[26], int_val(5));
    assert_eq!(items[27], DetachedValue::Float(5.0));
    assert_eq!(items[28], DetachedValue::Imm(RED_TRUE));
}

#[test]
fn test_safe_navigation_operator() {
    let src = r#"
class Node
  attr_accessor :val, :next_node
  def initialize(val, next_node = nil)
    @val = val
    @next_node = next_node
  end
  def add(n)
    @val + n
  end
end

class Box
  attr_accessor :hits, :inner
  def initialize(inner)
    @hits = 0
    @inner = inner
  end
  def get
    @hits += 1
    @inner
  end
end

def main(_state, _msg)
  n1 = Node.new(10, Node.new(20, nil))
  r1 = n1&.next_node&.add(5)
  r2 = n1&.next_node&.next_node&.add(5)
  r3 = nil&.foo&.bar(1)

  # Single receiver evaluation check
  b = Box.new(Node.new(7))
  ev = b.get&.add(3)
  hits = b.hits

  # Optional blocks with &.
  arr = [1, 2, 3]
  m1 = arr&.map { |x| x * 10 }
  m2 = nil&.map { |x| x * 10 }

  # Keyword method name
  c1 = arr&.class
  c2 = nil&.class

  [r1, r2, r3, ev, hits, m1, m2, c1, c2]
end
"#;
    let res = run_ruby("safe_nav", src);
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            int_val(25),
            DetachedValue::Imm(RED_NIL),
            DetachedValue::Imm(RED_NIL),
            int_val(10),
            int_val(1),
            DetachedValue::Array(vec![int_val(10), int_val(20), int_val(30)]),
            DetachedValue::Imm(RED_NIL),
            sym_val("Array"),
            DetachedValue::Imm(RED_NIL),
        ])
    );
}

#[test]
fn test_destructuring_multi_assignment() {
    let src = r#"
class Pair
  attr_reader :a, :b
  def set(p)
    @a, @b = p
  end
end

def main(_state, _msg)
  a, b = 1, 2
  a, b = b, a

  x, y, z = [10, 20]
  sx, sy = 42

  head, *tail = [1, 2, 3, 4]
  first, *mid, last = [10, 20, 30, 40, 50]
  *init, end_v = [7, 8, 9]

  keep, _, keep2 = [100, 999, 200]

  p = Pair.new
  p.set([55, 66])

  [a, b, x, y, z, sx, sy, head, tail, first, mid, last, init, end_v, keep, keep2, p.a, p.b]
end
"#;
    let res = run_ruby("multi_assign", src);
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            int_val(2),
            int_val(1),
            int_val(10),
            int_val(20),
            DetachedValue::Imm(RED_NIL),
            int_val(42),
            DetachedValue::Imm(RED_NIL),
            int_val(1),
            DetachedValue::Array(vec![int_val(2), int_val(3), int_val(4)]),
            int_val(10),
            DetachedValue::Array(vec![int_val(20), int_val(30), int_val(40)]),
            int_val(50),
            DetachedValue::Array(vec![int_val(7), int_val(8)]),
            int_val(9),
            int_val(100),
            int_val(200),
            int_val(55),
            int_val(66),
        ])
    );
}

#[test]
fn test_splats_double_splats_and_literal_expansion() {
    let src = r#"
def collect(a, *rest, **opts)
  [a, rest, opts]
end

def only_args(*args)
  args
end

def only_kw(**kwargs)
  kwargs
end

def add3(a, b, c)
  a + b + c
end

class Builder
  def self.make(tag, *items, **meta)
    [tag, items, meta]
  end

  def pack(x, *ys, **opts)
    [x, ys, opts]
  end
end

def main(_state, _msg)
  c1 = collect(1, 2, 3, mode: :fast, retries: 2)
  arr = [20, 30]
  extra = { c: 3, d: 4 }
  c2 = collect(10, *arr, 40, a: 1, **extra)

  oa = only_args(1, 2, 3)
  okw = only_kw(x: 9, **extra)
  s3 = add3(1, *arr)

  b = Builder.new
  bm = Builder.make(:ok, 5, *arr, **extra)
  bp = b.pack(100, *arr, k: :v)

  # Literals
  la = [1, *arr, 4]
  lh = { a: 1, **extra, b: 2 }

  # Lambda / proc splats
  lam = ->(a, *rest) { [a, rest] }
  lr1 = lam.call(1, 2, 3, 4)
  lr2 = lam.call(9, *arr)

  lkw = ->(*args, **opts) { [args, opts] }
  lkr = lkw.call(1, 2, foo: :bar)

  [c1, c2, oa, okw[:x], okw[:c], s3, bm, bp, la, lh[:a], lh[:b], lh[:c], lh[:d], lr1, lr2, lkr]
end
"#;
    let res = run_ruby("splats", src);
    let DetachedValue::Array(items) = res else {
        panic!("expected array, got {res:?}");
    };
    assert_eq!(
        items[0],
        DetachedValue::Array(vec![
            int_val(1),
            DetachedValue::Array(vec![int_val(2), int_val(3)]),
            DetachedValue::Map(vec![
                (sym_val("mode"), sym_val("fast")),
                (sym_val("retries"), int_val(2)),
            ]),
        ])
    );
    assert_eq!(
        items[1],
        DetachedValue::Array(vec![
            int_val(10),
            DetachedValue::Array(vec![int_val(20), int_val(30), int_val(40)]),
            DetachedValue::Map(vec![
                (sym_val("a"), int_val(1)),
                (sym_val("c"), int_val(3)),
                (sym_val("d"), int_val(4)),
            ]),
        ])
    );
    assert_eq!(
        items[2],
        DetachedValue::Array(vec![int_val(1), int_val(2), int_val(3)])
    );
    assert_eq!(items[3], int_val(9));
    assert_eq!(items[4], int_val(3));
    assert_eq!(items[5], int_val(51));
    assert_eq!(
        items[6],
        DetachedValue::Array(vec![
            sym_val("ok"),
            DetachedValue::Array(vec![int_val(5), int_val(20), int_val(30)]),
            DetachedValue::Map(vec![
                (sym_val("c"), int_val(3)),
                (sym_val("d"), int_val(4)),
            ]),
        ])
    );
    assert_eq!(
        items[7],
        DetachedValue::Array(vec![
            int_val(100),
            DetachedValue::Array(vec![int_val(20), int_val(30)]),
            DetachedValue::Map(vec![(sym_val("k"), sym_val("v"))]),
        ])
    );
    assert_eq!(
        items[8],
        DetachedValue::Array(vec![int_val(1), int_val(20), int_val(30), int_val(4)])
    );
    assert_eq!(items[9], int_val(1));
    assert_eq!(items[10], int_val(2));
    assert_eq!(items[11], int_val(3));
    assert_eq!(items[12], int_val(4));
    assert_eq!(
        items[13],
        DetachedValue::Array(vec![
            int_val(1),
            DetachedValue::Array(vec![int_val(2), int_val(3), int_val(4)]),
        ])
    );
    assert_eq!(
        items[14],
        DetachedValue::Array(vec![
            int_val(9),
            DetachedValue::Array(vec![int_val(20), int_val(30)]),
        ])
    );
    assert_eq!(
        items[15],
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![int_val(1), int_val(2)]),
            DetachedValue::Map(vec![(sym_val("foo"), sym_val("bar"))]),
        ])
    );
}

#[test]
fn test_heredocs_and_shl_disambiguation() {
    let src = r#"
def pair(a, b)
  [a.strip, b.strip]
end

def main(_state, _msg)
  name = "Red"
  plain = <<EOF
hello #{name}
line 2
EOF

  ind_end = <<-TXT
alpha
  TXT

  sq = <<~SQL.strip
      SELECT *
      FROM users
      WHERE name = '#{name}'
  SQL

  lit = <<~'RAW'.strip
      no #{interp} here
      ok
  RAW

  dbl = <<~"DBL".strip
      hi #{name}!
  DBL

  two = pair(<<~A, <<~B)
      first
  A
      second
  B

  # Ensure `<<` append still works
  arr = []
  arr << 1
  arr << 2

  [plain, ind_end, sq, lit, dbl, two, arr]
end
"#;
    let res = run_ruby("heredocs", src);
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            str_val("hello Red\nline 2\n"),
            str_val("alpha\n"),
            str_val("SELECT *\nFROM users\nWHERE name = 'Red'"),
            str_val("no #{interp} here\nok"),
            str_val("hi Red!"),
            DetachedValue::Array(vec![str_val("first"), str_val("second")]),
            DetachedValue::Array(vec![int_val(1), int_val(2)]),
        ])
    );
}

#[test]
fn test_fs_dir_and_time_os_primitives() {
    let dir = TempDir::new("os_fs_dir_time");
    let root = dir.0.to_str().unwrap().replace('\\', "\\\\");
    let src = format!(
        r#"
def main(_state, _msg)
  base = "{root}/sub/deep"
  Dir.mkdir_p(base)
  f1 = base + "/b.txt"
  f2 = base + "/a.txt"

  e_before = File.exist?(f1)
  w_len = File.write(f1, "hello")
  a_len = File.append(f1, " world")
  File.write(f2, "ok")
  e_after = File.exists?(f1)
  content = File.read(f1)
  st = File.stat(f1)
  entries = Dir.entries(base)

  File.delete(f1)
  File.delete(f2)
  e_del = File.exist?(f1)
  Dir.rmdir(base)

  t_ms1 = Time.now_ms
  t_f = Time.now
  m_ns1 = Time.monotonic_ns
  m_ms1 = Time.monotonic_ms
  m_ns2 = Time.monotonic_ns

  [e_before, w_len, a_len, e_after, content,
   st["size"], st["is_file"], st["is_dir"], st["mtime_ms"] > 0,
   entries, e_del, t_ms1 > 1000000000000, t_f > 1000000000.0, m_ms1 >= 0, m_ns2 >= m_ns1]
end
"#
    );
    let res = run_ruby("os_fs_dir_time", &src);
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RED_FALSE),
            int_val(5),
            int_val(6),
            DetachedValue::Imm(RED_TRUE),
            str_val("hello world"),
            int_val(11),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Array(vec![str_val("a.txt"), str_val("b.txt")]),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
        ])
    );
}

#[test]
fn test_http_client_loopback_plain_and_chunked() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let srv = thread::spawn(move || {
        for i in 0..3 {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).expect("read");
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            if i == 0 {
                assert!(req.starts_with("GET /hello HTTP/1.1\r\n"));
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld";
                sock.write_all(resp.as_bytes()).unwrap();
            } else if i == 1 {
                assert!(req.starts_with("POST /echo HTTP/1.1\r\n"));
                assert!(req.to_ascii_lowercase().contains("x-test: 123"));
                assert!(req.ends_with("{\"a\":1}"));
                let resp = "HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n chunk\r\n0\r\n\r\n";
                sock.write_all(resp.as_bytes()).unwrap();
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nasync";
                sock.write_all(resp.as_bytes()).unwrap();
            }
        }
    });

    let src = format!(
        r#"
def main(_state, _msg)
  r1 = nif_call("http_request", ["GET", "http://127.0.0.1:{port}/hello"])
  r2 = nif_call("http_request", [
    "POST",
    "http://127.0.0.1:{port}/echo",
    {{ "X-Test" => "123", "Content-Type" => "application/json" }},
    "{{\"a\":1}}",
    {{ timeout_ms: 3000 }}
  ])
  nif_call_async("http_request", ["GET", "http://127.0.0.1:{port}/async"], :http_done)
  r3 = receive
  [
    r1["status"], r1["headers"]["content-type"], r1["body"],
    r2["status"], r2["body"],
    r3[0], r3[1]["status"], r3[1]["body"]
  ]
end
"#
    );
    let res = run_ruby("http_plain", &src);
    srv.join().unwrap();
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            int_val(200),
            str_val("text/plain"),
            str_val("world"),
            int_val(201),
            str_val("hello chunk"),
            sym_val("http_done"),
            int_val(200),
            str_val("async"),
        ])
    );
}

#[test]
fn test_https_client_loopback_against_tls_listen() {
    let dir = TempDir::new("https_loopback");
    let cert_path = dir.0.join("cert.pem");
    let key_path = dir.0.join("key.pem");

    let cert_out = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key_path.to_str().unwrap(),
            "-out",
            cert_path.to_str().unwrap(),
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
        ])
        .output()
        .expect("invoke openssl req");
    assert!(
        cert_out.status.success(),
        "openssl req failed: {}",
        String::from_utf8_lossy(&cert_out.stderr)
    );

    let cert_s = cert_path.to_str().unwrap();
    let key_s = key_path.to_str().unwrap();
    let slab = dir.0.join("https.red.dust");
    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");

    let src = format!(
        r#"
def on_conn(state, msg)
  if msg.nil?
    tcp_close(state)
    return 0
  end
  resp = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\ntls-hello"
  tcp_write(state, resp)
  tcp_close(state)
  0
end

def main(_state, _msg)
  sock = tls_listen(0, "{cert_s}", "{key_s}", :on_conn)
  port = tcp_local_port(sock)
  r_ca = nif_call("http_request", [
    "GET",
    "https://127.0.0.1:" + port.to_s + "/secure",
    {{}},
    "",
    {{ ca_file: "{cert_s}", timeout_ms: 5000 }}
  ])
  r_insec = nif_call("http_request", [
    "GET",
    "https://127.0.0.1:" + port.to_s + "/insecure",
    {{}},
    "",
    {{ insecure: true, timeout_ms: 5000 }}
  ])
  tcp_close(sock)
  [r_ca["status"], r_ca["body"], r_insec["status"], r_insec["body"]]
end
"#
    );
    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let res = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(10),
    )
    .expect("run");
    assert_eq!(
        res,
        DetachedValue::Array(vec![
            int_val(200),
            str_val("tls-hello"),
            int_val(200),
            str_val("tls-hello"),
        ])
    );
}

#[test]
fn test_warm_red_dust_reload_determinism_v2_features() {
    let dir = TempDir::new("warm_reload_v2");
    let slab = dir.0.join("v2.red.dust");
    let src = r#"
def fmt(prefix, *nums, **opts)
  s = <<~MSG.strip
    #{prefix}: #{nums.join(",")}
  MSG
  m = s.match(/(\w+):\s*([\d,]+)/)
  [m&.first, opts[:tag]]
end

def main(_state, _msg)
  a, *rest = [1, 2, 3]
  fmt("nums", a, *rest, tag: :ok)
end
"#;
    // Cold run
    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open cold");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load cold");
        let r = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(3),
        )
        .expect("run cold");
        assert_eq!(
            r,
            DetachedValue::Array(vec![str_val("nums: 1,2,3"), sym_val("ok")])
        );
    }
    // Warm reload from persisted red.dust
    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open warm");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load warm");
        let r = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(3),
        )
        .expect("run warm");
        assert_eq!(
            r,
            DetachedValue::Array(vec![str_val("nums: 1,2,3"), sym_val("ok")])
        );
    }
}
