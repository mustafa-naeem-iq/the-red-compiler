use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use red_compiler::{
    intern_symbol, load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue,
    RedValue, RED_FALSE, RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_erg_{}_{}_{}", name, std::process::id(), id));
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
    let slab = dir.0.join("erg.red.dust");
    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(2),
    )
    .expect("run")
}

fn int_val(n: i64) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_int(n).0)
}

fn sym_val(s: &str) -> DetachedValue {
    DetachedValue::Imm(RedValue::from_symbol(intern_symbol(s)).0)
}

#[test]
fn test_attr_macros_custom_setters_and_short_circuit_assign() {
    let src = r#"
module Identifiable
  attr_reader :id
end

class Tracker
  include Identifiable
  attr_accessor :name, :val, :evals
  attr_writer :secret

  def initialize(id, val = nil)
    @id = id
    @name = "init"
    @val = val
    @secret = "none"
    @evals = 0
  end

  def tag
    @secret
  end

  def tag=(v)
    @secret = "tag:" + v
  end

  def reveal_secret
    @secret
  end

  def bump_and(x)
    @evals += 1
    x
  end

  def self_assign_ivars
    @hits ||= 0
    @hits ||= 99
    @hits += 2
    @hits *= 5
    @hits /= 2
    @hits %= 4
    @hits &&= @hits + 10
    @missing_and &&= 123
    [@hits, @missing_and]
  end
end

class BoxedHolder
  attr_accessor :pick_count, :item

  def initialize(item)
    @pick_count = 0
    @item = item
  end

  def target
    @pick_count += 1
    @item
  end
end

def main(_state, _msg)
  t = Tracker.new(42, 7)
  t.name = "red"
  t.tag = "fast"
  t.tag ||= "ignored"
  t.secret = "hidden"

  # Receiver evaluated once and RHS short-circuits when truthy
  holder = BoxedHolder.new(t)
  holder.target.val ||= t.bump_and(999)
  r1 = t.val
  t.val = nil
  holder.target.val ||= t.bump_and(55)
  r2 = t.val
  holder.target.val &&= t.bump_and(66)
  r3 = t.val
  t.val = false
  holder.target.val &&= t.bump_and(888)
  r4 = t.val

  # Previously unassigned local ||= vs &&=
  fresh_or ||= t.bump_and(11)
  fresh_or ||= t.bump_and(777)
  fresh_and &&= t.bump_and(999)

  # Compound operators on local & hash/array index ||= / &&=
  n = 3
  n *= 4
  n /= 2
  n %= 4
  h = { a: 10 }
  h[:a] ||= t.bump_and(99)
  h[:b] ||= t.bump_and(25)
  h[:b] &&= 30
  h[:c] &&= t.bump_and(99)
  arr = [nil, 5]
  arr[0] ||= 1
  arr[1] ||= t.bump_and(99)

  ivar_res = t.self_assign_ivars

  [
    t.id,
    t.name,
    t.reveal_secret,
    holder.pick_count,
    r1, r2, r3, r4,
    t.evals,
    fresh_or,
    fresh_and,
    n,
    h[:a], h[:b], h[:c],
    arr[0], arr[1],
    ivar_res[0], ivar_res[1]
  ]
end
"#;

    let out = run_ruby("attrs", src);
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            int_val(42),
            DetachedValue::Str("red".into()),
            DetachedValue::Str("hidden".into()),
            int_val(4),
            int_val(7),
            int_val(55),
            int_val(66),
            DetachedValue::Imm(RED_FALSE),
            int_val(4),
            int_val(11),
            DetachedValue::Imm(RED_NIL),
            int_val(2),
            int_val(10),
            int_val(30),
            DetachedValue::Imm(RED_NIL),
            int_val(1),
            int_val(5),
            int_val(11),
            DetachedValue::Imm(RED_NIL),
        ])
    );
}

#[test]
fn test_reflection_class_is_a_kind_of_instance_of_respond_to() {
    let src = r#"
module Speakable
  def speak
    "hi"
  end
end

class Animal
  def breathe
    true
  end
end

class Mammal < Animal
  include Speakable
end

class Dog < Mammal
  def bark
    "woof"
  end
end

class Unrelated
end

def main(_state, _msg)
  dog = Dog.new
  f = lambda { |x| x + 1 }
  dyn_yes = :speak
  dyn_no = "missing"
  [
    42.class,
    3.5.class,
    "hi".class,
    [1, 2].class,
    { a: 1 }.class,
    :sym.class,
    nil.class,
    true.class,
    false.class,
    (1..3).class,
    f.class,
    dog.class,
    42.is_a?(Integer),
    42.is_a?(Numeric),
    42.is_a?(Object),
    42.is_a?(String),
    3.5.kind_of?(Numeric),
    3.5.kind_of?(Integer),
    42.instance_of?(Integer),
    42.instance_of?(Numeric),
    dog.is_a?(Dog),
    dog.is_a?(Mammal),
    dog.is_a?(Animal),
    dog.is_a?(Speakable),
    dog.is_a?(Object),
    dog.is_a?(Unrelated),
    dog.instance_of?(Dog),
    dog.instance_of?(Mammal),
    (1..5).respond_to?(:cover?),
    42.respond_to?(:keys),
    { x: 1 }.respond_to?(:keys),
    dog.respond_to?(:bark),
    dog.respond_to?(:breathe),
    dog.respond_to?(dyn_yes),
    dog.respond_to?(dyn_no),
    dog.respond_to?(:to_s)
  ]
end
"#;

    let out = run_ruby("reflect", src);
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            sym_val("Integer"),
            sym_val("Float"),
            sym_val("String"),
            sym_val("Array"),
            sym_val("Hash"),
            sym_val("Symbol"),
            sym_val("NilClass"),
            sym_val("TrueClass"),
            sym_val("FalseClass"),
            sym_val("Range"),
            sym_val("Proc"),
            sym_val("Dog"),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
        ])
    );
}

#[test]
fn test_super_multi_level_mixins_args_kwargs_and_blocks() {
    let src = r#"
module StepMixin
  def compute(x, y = 2, scale: 1)
    super * scale
  end

  def zero_arg(a = 10)
    a + super()
  end
end

class Base
  def compute(x, y = 2, scale: 1)
    v = if block_given?
      yield(x + y)
    else
      x + y
    end
    v * scale
  end

  def zero_arg
    100
  end

  def kw_chain(base:, mult: 2)
    base * mult
  end
end

class Child < Base
  include StepMixin

  def compute(x, y = 2, scale: 1)
    super(x + 1, y, scale: scale)
  end

  def kw_chain(base:, mult: 2)
    super + 5
  end
end

class GrandChild < Child
  def compute(x, y = 2, scale: 1)
    super + 1000
  end

  def kw_chain(base:, mult: 2)
    super(base: base + 1, mult: mult) * 10
  end
end

def main(_state, _msg)
  g = GrandChild.new
  c1 = g.compute(3, 4, scale: 2) do |n|
    n * 10
  end
  # Base gets x=4, y=4 => yield(8)=80 => *scale(2)=160
  # StepMixin => super * scale(2) = 320
  # GrandChild => 320 + 1000 = 1320

  c2 = g.zero_arg(7) # 7 + 100 = 107
  c3 = g.kw_chain(base: 4, mult: 3) # (((4+1)*3) + 5) * 10 = 200
  c4 = g.kw_chain(base: 4) # (((4+1)*2) + 5) * 10 = 150
  [c1, c2, c3, c4]
end
"#;

    let out = run_ruby("super", src);
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            int_val(1320),
            int_val(107),
            int_val(200),
            int_val(150),
        ])
    );
}

#[test]
fn test_ranges_ops_enumerables_case_gc_and_mailbox() {
    let src = r#"
class CustomBag
  def initialize(items)
    @items = items
  end

  def include?(x)
    x == 77
  end

  def to_a
    @items
  end
end

def poly_include(c, v)
  c.include?(v)
end

def poly_to_a(c)
  c.to_a
end

def worker(_state, r)
  sender = sender_pid
  mapped = r.map { |x| x * 2 }
  send(sender, [r, mapped])
end

def main(_state, _msg)
  r1 = 1..5
  r2 = 1...5
  re = 5..1
  rx = 5...5
  rn = -2..1

  sum_each = 0
  r1.each { |x| sum_each += x }

  cb = ->(x) { x * x }
  mapped_proc = r2.map(&cb)
  evens = r1.select { |x| x % 2 == 0 }
  odds = r1.reject { |x| x % 2 == 0 }
  red_init = r1.reduce(10) { |acc, x| acc + x }
  red_plain = r1.reduce { |acc, x| acc + x }
  any_gt4 = r1.any? { |x| x > 4 }
  all_pos = r1.all? { |x| x > 0 }
  found = r1.find { |x| x > 3 }

  idx_sum = 0
  (10..12).each_with_index { |val, idx| idx_sum += val + idx }

  # Case with literal and dynamic ranges
  dyn_r = 10..20
  labels = []
  [0, 3, 5, 15].each do |k|
    lbl = case k
    when 1..4
      "low"
    when 5...10
      "mid"
    when dyn_r
      "high"
    else
      "other"
    end
    labels.push(lbl)
  end

  # GC pressure while holding range & polymorphic override dispatch
  i = 0
  while i < 1500
    tmp = [i, i + 1, i + 2].to_s
    i += 1
  end
  bag = CustomBag.new([9, 8])

  w = spawn(:worker, nil)
  send(w, 2..4)
  msg = receive

  [
    r1.to_a,
    r2.to_a,
    re.to_a,
    rx.to_a,
    rn.to_a,
    r1.length,
    r2.size,
    re.empty?,
    r1.include?(5),
    r2.include?(5),
    r1.cover?(3),
    r1.first,
    r1.last,
    r2.begin,
    r2.end,
    r1.exclude_end?,
    r2.exclude_end?,
    r2.min,
    r2.max,
    re.min,
    r2.to_s,
    sum_each,
    mapped_proc,
    evens,
    odds,
    red_init,
    red_plain,
    any_gt4,
    all_pos,
    found,
    idx_sum,
    labels,
    poly_include(bag, 77),
    poly_include(r1, 4),
    poly_to_a(bag),
    msg[0],
    msg[1]
  ]
end
"#;

    let out = run_ruby("ranges", src);
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![
                int_val(1),
                int_val(2),
                int_val(3),
                int_val(4),
                int_val(5)
            ]),
            DetachedValue::Array(vec![int_val(1), int_val(2), int_val(3), int_val(4)]),
            DetachedValue::Array(vec![]),
            DetachedValue::Array(vec![]),
            DetachedValue::Array(vec![int_val(-2), int_val(-1), int_val(0), int_val(1)]),
            int_val(5),
            int_val(4),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            int_val(1),
            int_val(5),
            int_val(1),
            int_val(5),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Imm(RED_TRUE),
            int_val(1),
            int_val(4),
            DetachedValue::Imm(RED_NIL),
            DetachedValue::Str("1...5".into()),
            int_val(15),
            DetachedValue::Array(vec![int_val(1), int_val(4), int_val(9), int_val(16)]),
            DetachedValue::Array(vec![int_val(2), int_val(4)]),
            DetachedValue::Array(vec![int_val(1), int_val(3), int_val(5)]),
            int_val(25),
            int_val(15),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            int_val(4),
            int_val(36), // (10+0) + (11+1) + (12+2)
            DetachedValue::Array(vec![
                DetachedValue::Str("other".into()),
                DetachedValue::Str("low".into()),
                DetachedValue::Str("mid".into()),
                DetachedValue::Str("high".into()),
            ]),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Array(vec![int_val(9), int_val(8)]),
            DetachedValue::Range {
                start: 2,
                end: 4,
                exclusive: false,
            },
            DetachedValue::Array(vec![int_val(4), int_val(6), int_val(8)]),
        ])
    );
}

#[test]
fn test_keyword_args_options_hash_and_compile_errors() {
    let ok_src = r#"
class Service
  attr_reader :name, :port

  def initialize(name:, port: 8080)
    @name = name
    @port = port
  end

  def call(path, method: "GET", retry_count: 1)
    @name + ":" + method + ":" + path + ":" + retry_count.to_s
  end
end

class AltService
  def call(path, method: "POST", retry_count: 3)
    "alt:" + method + ":" + path + ":" + retry_count.to_s
  end
end

def poly_call(svc, p, m)
  svc.call(p, method: m)
end

def opts_fn(opts = {})
  [opts[:host], opts[:port]]
end

def mixed_fn(base, mult:, offset: 0)
  base * mult + offset
end

def main(_state, _msg)
  s1 = Service.new(name: "api")
  s2 = Service.new(port: 9000, name: "admin")
  a = AltService.new
  [
    s1.name,
    s1.port,
    s2.port,
    mixed_fn(5, mult: 3),
    mixed_fn(5, offset: 2, mult: 4),
    poly_call(s1, "/v1", "PUT"),
    poly_call(a, "/v2", "DELETE"),
    opts_fn(host: "localhost", port: 8080)
  ]
end
"#;

    let out = run_ruby("kwargs", ok_src);
    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Str("api".into()),
            int_val(8080),
            int_val(9000),
            int_val(15),
            int_val(22),
            DetachedValue::Str("api:PUT:/v1:1".into()),
            DetachedValue::Str("alt:DELETE:/v2:3".into()),
            DetachedValue::Array(vec![DetachedValue::Str("localhost".into()), int_val(8080)]),
        ])
    );

    let dir = TempDir::new("kw_errs");
    let slab = dir.0.join("kw_err.red.dust");
    let sys = ActorSystem::open(&slab, 16, 128 * 1024, 1, 1000).expect("open");

    let missing_req = r#"
def req_fn(a:, b: 1)
  a + b
end
def main(_s, _m)
  req_fn(b: 2)
end
"#;
    assert!(
        load_ruby_program(&sys, missing_req, CoatQuality::Sealed).is_err(),
        "missing required keyword arg must be rejected"
    );

    let unknown_kw = r#"
def req_fn(a:, b: 1)
  a + b
end
def main(_s, _m)
  req_fn(a: 1, c: 3)
end
"#;
    assert!(
        load_ruby_program(&sys, unknown_kw, CoatQuality::Sealed).is_err(),
        "unknown keyword arg must be rejected"
    );
}

#[test]
fn test_minor_ergonomics_and_warm_red_dust_reload() {
    let dir = TempDir::new("warm");
    let slab = dir.0.join("warm.red.dust");
    let src = r#"
class Greeter
  def greet(ok)
    puts "warm test running"
    if ok then 100 else 200 end
  end
end

def main(_state, _msg)
  g = Greeter.new
  v = g.greet(true)
  arr = [10, 20, 30]
  stmt_res = 0
  if arr.include?(20) then stmt_res = 7 end
  [v, stmt_res, arr.first, arr.last, arr.to_a, [].first]
end
"#;
    let expected = DetachedValue::Array(vec![
        int_val(100),
        int_val(7),
        int_val(10),
        int_val(30),
        DetachedValue::Array(vec![int_val(10), int_val(20), int_val(30)]),
        DetachedValue::Imm(RED_NIL),
    ]);

    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("cold open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("cold load");
        assert!(prog.cold_compiled > 0);
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("cold run");
        assert_eq!(out, expected);
    }

    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("warm open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("warm load");
        assert_eq!(prog.cold_compiled, 0);
        assert!(prog.warm_hits > 0);
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("warm run");
        assert_eq!(out, expected);
    }
}

#[test]
fn test_class_and_module_singleton_methods() {
    let dir = TempDir::new("singleton_warm");
    let slab = dir.0.join("singleton.red.dust");
    let src = r#"
module MathUtil
  def self.scale(x, by: 2)
    x * by
  end

  def bonus
    1
  end
end

class User
  include MathUtil
  attr_reader :name, :role

  def initialize(name:, role: "user")
    @name = name
    @role = role
  end

  def self.helper(s)
    "[" + s + "]"
  end

  def self.build(name:, role: "user")
    tagged = self.helper(name)
    bare = helper(role)
    new(name: tagged, role: bare)
  end

  def self.tag
    "class_tag"
  end

  def tag
    "inst_tag:" + @name
  end

  def self.make(x)
    x * 2
  end
end

class Admin < User
  def self.make(x)
    super(x) + 100
  end
end

def main(_state, _msg)
  u = User.build(name: "ali")
  a = Admin.build(name: "omar", role: "root")
  [
    u.class,
    u.name,
    u.role,
    u.tag,
    User.tag,
    a.class,
    a.name,
    a.role,
    a.bonus,
    User.make(5),
    Admin.make(5),
    MathUtil.scale(7, by: 3),
    MathUtil.scale(7),
    User.respond_to?(:build),
    User.respond_to?(:new),
    User.respond_to?(:scale),
    User.respond_to?(:nope),
    u.respond_to?(:scale),
    u.respond_to?(:bonus)
  ]
end
"#;

    let expected = DetachedValue::Array(vec![
        sym_val("User"),
        DetachedValue::Str("[ali]".into()),
        DetachedValue::Str("[user]".into()),
        DetachedValue::Str("inst_tag:[ali]".into()),
        DetachedValue::Str("class_tag".into()),
        sym_val("Admin"),
        DetachedValue::Str("[omar]".into()),
        DetachedValue::Str("[root]".into()),
        int_val(1),
        int_val(10),
        int_val(110),
        int_val(21),
        int_val(14),
        DetachedValue::Imm(RED_TRUE),
        DetachedValue::Imm(RED_TRUE),
        DetachedValue::Imm(RED_FALSE),
        DetachedValue::Imm(RED_FALSE),
        DetachedValue::Imm(RED_FALSE),
        DetachedValue::Imm(RED_TRUE),
    ]);

    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("cold open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("cold load");
        assert!(prog.cold_compiled > 0);
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("cold run");
        assert_eq!(out, expected);
    }

    {
        let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("warm open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("warm load");
        assert_eq!(prog.cold_compiled, 0);
        assert!(prog.warm_hits > 0);
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(2),
        )
        .expect("warm run");
        assert_eq!(out, expected);
    }

    // Confirm module singleton methods are not mixed into including classes as instance methods
    let leak_src = r#"
module M
  def self.util_only
    123
  end
end
class C
  include M
end
def main(_s, _m)
  C.new.util_only
end
"#;
    let sys_err = ActorSystem::open(&dir.0.join("leak.red.dust"), 16, 128 * 1024, 1, 1000)
        .expect("leak open");
    assert!(
        load_ruby_program(&sys_err, leak_src, CoatQuality::Sealed).is_err(),
        "module def self.* must not become an instance method on including classes"
    );
}
