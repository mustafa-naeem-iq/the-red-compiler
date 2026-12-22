use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorHeap, ActorSystem, CoatQuality, DetachedValue, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_gem_{}_{}_{}", name, std::process::id(), id));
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
    let slab = dir.0.join("gem.red.dust");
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

#[test]
fn test_constants_lexical_and_qualified() {
    let src = r#"
TOP = 100

module Outer
  VERSION = "1.2.3"
  SHARED = 7

  def self.info
    [VERSION, SHARED, TOP]
  end

  module Inner
    SHARED = 42

    def self.vals
      [SHARED, VERSION, TOP, Outer::SHARED]
    end
  end
end

class Box
  TAG = "box"

  def describe
    [TAG, Outer::VERSION, TOP]
  end
end

[Outer::VERSION, Outer.info, Outer::Inner.vals, Box.new.describe, "x".is_a?(String)]
"#;
    let out = run_ruby("consts", src);
    assert_eq!(
        out.display_string(),
        "[1.2.3, [1.2.3, 7, 100], [42, 1.2.3, 100, 7], [box, 1.2.3, 100], true]"
    );
}

#[test]
fn test_bitwise_operators_and_shifts() {
    let src = r#"
a = 10
b = 6
arr = [1]
arr << 2
[
  ~0,
  ~3,
  ~(-1),
  (5 + 3) & ~3,
  a & b,
  a | b,
  a ^ b,
  1 << 4,
  16 >> 2,
  (-1) >> 5,
  8 >> 100,
  arr,
  (true && false),
  (false || true),
  [10, 20].map { |x| x * 2 }
]
"#;
    let out = run_ruby("bitwise", src);
    assert_eq!(
        out.display_string(),
        "[-1, -4, 0, 8, 2, 14, 12, 16, 4, -1, 0, [1, 2], false, true, [20, 40]]"
    );
}

#[test]
fn test_module_function_visibility_and_colon_calls() {
    let src = r#"
module BareMod
  module_function

  def triple(x)
    x * 3
  end

  private
  public
  protected

  def inc(x)
    x + 1
  end
end

module SymMod
  def pair(a, b)
    [a, b]
  end

  module_function :pair
end

class Consumer
  include BareMod
  include SymMod

  private

  def use_both
    [triple(4), inc(9), pair("x", "y")]
  end

  public

  def run
    use_both
  end
end

[
  BareMod.triple(5),
  BareMod::triple(6),
  BareMod.inc(10),
  SymMod.pair(1, 2),
  SymMod::pair(3, 4),
  Consumer.new.run
]
"#;
    let out = run_ruby("modfn", src);
    assert_eq!(
        out.display_string(),
        "[15, 18, 11, [1, 2], [3, 4], [12, 10, [x, y]]]"
    );
}

#[test]
fn test_interpolated_regex_quote_and_symmetric_not_match() {
    let src = r#"
pattern = "a.b+c(1)"
re = /\A#{Regexp.quote(pattern)}/
escaped = Regexp.escape("x*y?z[0]{1}^$|/")
[
  (re !~ "a.b+c(1)zzz"),
  ("a.b+c(1)zzz" !~ re),
  (re !~ "axb+c(1)zzz"),
  ("axb+c(1)zzz" !~ re),
  ((re =~ "a.b+c(1)zzz") == 0),
  escaped
]
"#;
    let out = run_ruby("regex", src);
    assert_eq!(
        out.display_string(),
        "[false, false, true, true, true, x\\*y\\?z\\[0\\]\\{1\\}\\^\\$\\|\\/]"
    );
}

#[test]
fn test_hash_default_gc_detach_wire_and_clear() {
    // Runtime check via Ruby
    let src = r#"
counts = Hash.new(0)
counts["a"] += 1
counts["a"] += 1
before = [counts["a"], counts["missing"], counts.size]
counts.clear
after = [counts.size, counts["a"], counts["missing"]]
[before, after]
"#;
    let out = run_ruby("hash_def", src);
    assert_eq!(out.display_string(), "[[2, 0, 1], [0, 0, 0]]");

    // Cheney GC tracing + detach/attach + dist wire round-trip
    let mut heap = ActorHeap::new();
    let def_str = heap.alloc_str("fallback".to_string()).expect("alloc str");
    let map = heap
        .alloc_map_with_default(Vec::new(), def_str)
        .expect("alloc map");
    let k = heap.alloc_str("k".to_string()).expect("alloc key");
    let v = heap.alloc_str("v".to_string()).expect("alloc val");
    heap.map_set(map, k, v).expect("set");

    // Allocate garbage then run Cheney GC
    for i in 0..10 {
        let _ = heap.alloc_str(format!("trash_{i}")).expect("trash");
    }
    let (remapped, reclaimed) = heap.collect_garbage(map);
    assert!(reclaimed >= 10);
    let miss_k = heap.alloc_str("nope".to_string()).expect("miss_k");
    let got_def = heap.map_get(remapped, miss_k).expect("get def");
    assert_eq!(heap.str_bytes(got_def).unwrap(), "fallback");

    let detached = heap.detach(remapped).expect("detach");
    assert!(matches!(detached, DetachedValue::MapWithDefault { .. }));
    let mut heap2 = ActorHeap::new();
    let reattached = heap2.attach(detached.clone()).expect("attach");
    let miss_k2 = heap2.alloc_str("nope".to_string()).expect("miss_k2");
    assert_eq!(
        heap2.str_bytes(heap2.map_get(reattached, miss_k2).unwrap()).unwrap(),
        "fallback"
    );
}

#[test]
fn test_string_slice_size_ljust_downto_and_core_reopen() {
    let src = r#"
class Array
  def sum_plus_one
    total = 0
    self.each { |x| total += x }
    total + 1
  end
end

class String
  def bang
    self + "!"
  end
end

word = "hello"
out = []
5.downto(1) do |i|
  next if i == 3
  break if i == 1
  out.push(word[0...i])
end

[
  word.size,
  word[0...3],
  word[1..3],
  word[-3..-1],
  word[10..12],
  "ab".ljust(5),
  "ab".ljust(6, "="),
  "abcdef".ljust(4, "="),
  out,
  [1, 2, 3].sum_plus_one,
  "hi".bang
]
"#;
    let out = run_ruby("stdlib_reopen", src);
    assert_eq!(
        out.display_string(),
        "[5, hel, ell, llo, nil, ab   , ab====, abcdef, [hello, hell, he], 7, hi!]"
    );
}

#[test]
fn test_defined_raise_respond_to_and_dynamic_send() {
    let src = r##"
MY_CONST = 99

class Tracker
  def initialize
    @unset = @unset if false
    @flag = false
    @nilv = nil
  end

  def check
    x = 1
    [
      defined?(@flag),
      defined?(@nilv),
      defined?(@never_set),
      defined?(x),
      defined?(MY_CONST),
      defined?(NO_SUCH_CONST_XYZ)
    ]
  end
end

class Receiver
  def greet(a, b)
    "#{a}:#{b}"
  end
end

class Dispatcher
  def run(target, meth, *args)
    unless target.respond_to? meth
      raise NoMethodError, "missing #{meth}"
    end
    res = []
    [target].each do |t|
      res.push(t.__send__(meth, *args))
    end
    res[0]
  end
end

def echo_actor(state, msg)
  msg
end

d = Dispatcher.new
r = Receiver.new
err = begin
  d.run(r, :nope, 1)
rescue => e
  e
end

p_fn = ->(x, y) { x + y }
actor = spawn(:echo_actor, nil)
send(actor, :ok)

[
  Tracker.new.check,
  d.run(r, :greet, "hi", "there"),
  d.run(r, "greet", "yo", "red"),
  p_fn.__send__(:call, 20, 22),
  err.start_with?("NoMethodError: missing nope"),
  Tracker.respond_to?(:new),
  Dispatcher.respond_to?("nonexistent")
]
"##;
    let out = run_ruby("defined_send", src);
    assert_eq!(
        out.display_string(),
        "[[instance-variable, instance-variable, nil, local-variable, constant, nil], hi:there, yo:red, 42, true, true, false]"
    );
}

#[test]
fn test_warm_red_dust_reload_determinism() {
    let src = r##"
module Util
  TAG = "v1"
  module_function
  def label(x)
    "#{TAG}:#{x.ljust(4, '_')}"
  end
end

class Array
  def last_label
    Util::label(self[0])
  end
end

["ab"].last_label
"##;
    let dir = TempDir::new("warm_reload");
    let slab = dir.0.join("warm.red.dust");

    let sys1 = ActorSystem::open(&slab, 128, 512 * 1024, 2, 5000).expect("open1");
    let p1 = load_ruby_program(&sys1, src, CoatQuality::Sealed).expect("load1");
    assert!(p1.cold_compiled > 0);
    let r1 = run_ruby_main(&sys1, &p1, DetachedValue::Imm(RED_NIL), Duration::from_secs(5))
        .expect("run1");
    drop(sys1);

    let sys2 = ActorSystem::open(&slab, 128, 512 * 1024, 2, 5000).expect("open2");
    let p2 = load_ruby_program(&sys2, src, CoatQuality::Sealed).expect("load2");
    assert_eq!(p2.cold_compiled, 0);
    assert!(p2.warm_hits > 0);
    let r2 = run_ruby_main(&sys2, &p2, DetachedValue::Imm(RED_NIL), Duration::from_secs(5))
        .expect("run2");
    assert_eq!(r1.display_string(), "v1:ab__");
    assert_eq!(r2.display_string(), "v1:ab__");
}
