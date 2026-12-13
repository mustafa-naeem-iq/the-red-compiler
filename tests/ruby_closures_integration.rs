use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorId, ActorSystem, CoatQuality, DetachedValue, RedValue,
    RED_FALSE, RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m21_{}_{}_{}", name, std::process::id(), id));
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
fn test_lambdas_procs_closures_shared_mutable_cells_and_nested_captures() {
    let dir = TempDir::new("closures_cells");
    let slab = dir.0.join("closures_cells.red.dust");
    let sys = ActorSystem::open(&slab, 128, 1024 * 1024, 2, 2000).expect("open");

    let src = r#"
class Vault
  def initialize(balance)
    @balance = balance
  end

  def label
    "vault:" + @balance.to_s
  end

  def make_ops(bonus)
    deposit = ->(amt) { @balance += amt + bonus }
    inspect_fn = lambda { label + ":ok" }
    [deposit, inspect_fn]
  end
end

def make_counter(start)
  c = start
  inc = ->(step = 1) { c += step }
  dec = proc { |step = 1| c -= step }
  read = Proc.new { c }
  [inc, dec, read]
end

def make_3level(a)
  ->(b) { ->(c) { a * 100 + b * 10 + c } }
end

def main(state, msg)
  add_def = ->(x, y = 10) { x + y }
  r_def1 = add_def.call(5)
  r_def2 = add_def.(5, 20)

  cnt = make_counter(10)
  cnt[0].call(5)
  cnt[0].()
  cnt[1].call(3)
  r_cnt = cnt[2].call

  r_3 = make_3level(4).(5).call(6)

  fns = []
  offset = 1
  [1, 2, 3].each do |x|
    fns << -> { x * 10 + offset }
  end
  offset = 2
  loop_res = fns.map { |f| f.call }

  v = Vault.new(100)
  ops = v.make_ops(5)
  after_dep = ops[0].call(20)
  lbl = ops[1].call

  [r_def1, r_def2, r_cnt, r_3, loop_res, after_dep, lbl]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run main");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Imm(RedValue::from_int(15).0),
            DetachedValue::Imm(RedValue::from_int(25).0),
            DetachedValue::Imm(RedValue::from_int(13).0),
            DetachedValue::Imm(RedValue::from_int(456).0),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(12).0),
                DetachedValue::Imm(RedValue::from_int(22).0),
                DetachedValue::Imm(RedValue::from_int(32).0),
            ]),
            DetachedValue::Imm(RedValue::from_int(125).0),
            DetachedValue::Str("vault:125:ok".into()),
        ])
    );
}

#[test]
fn test_yield_block_given_and_amp_block_dsl_router() {
    let dir = TempDir::new("yield_dsl");
    let slab = dir.0.join("yield_dsl.red.dust");
    let sys = ActorSystem::open(&slab, 128, 1024 * 1024, 2, 2000).expect("open");

    let src = r#"
class Router
  def initialize
    @routes = {}
  end

  def get(path, &handler)
    @routes[path] = handler
  end

  def dispatch(path, req)
    if @routes.has_key?(path)
      return @routes[path].call(req)
    end
    "404:" + path
  end
end

def unblocked_helper
  block_given?
end

def with_check
  if !block_given?
    return ["no_block", unblocked_helper]
  end
  [yield(7), unblocked_helper]
end

def must_yield
  yield(99)
end

def forward_block(val, &blk)
  with_check(&blk)
end

def main(state, msg)
  r1 = with_check
  r2 = with_check { |n| n * 3 }
  r3 = forward_block(0) { |n| n + 100 }

  err_caught = begin
    must_yield
    "ok"
  rescue => err
    err
  end

  app = Router.new
  prefix = "hi:"
  app.get("/hello") { |req| prefix + req["name"] }
  app.get("/sum") { |req| req["a"] + req["b"] }

  res_h = app.dispatch("/hello", { "name" => "ruby" })
  res_s = app.dispatch("/sum", { "a" => 12, "b" => 30 })
  res_m = app.dispatch("/missing", {})

  [r1, r2, r3, err_caught, res_h, res_s, res_m]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run main");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![
                DetachedValue::Str("no_block".into()),
                DetachedValue::Imm(RED_FALSE),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(21).0),
                DetachedValue::Imm(RED_FALSE),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(107).0),
                DetachedValue::Imm(RED_FALSE),
            ]),
            DetachedValue::Str("LocalJumpError: no block given (yield)".into()),
            DetachedValue::Str("hi:ruby".into()),
            DetachedValue::Imm(RedValue::from_int(42).0),
            DetachedValue::Str("404:/missing".into()),
        ])
    );
}

#[test]
fn test_ternary_and_extended_enumerables_with_blocks_and_procs() {
    let dir = TempDir::new("ternary_enum");
    let slab = dir.0.join("ternary_enum.red.dust");
    let sys = ActorSystem::open(&slab, 128, 1024 * 1024, 2, 2000).expect("open");

    let src = r#"
def classify(n)
  n > 10 ? "big" : (n > 0 ? "pos" : "nonpos")
end

def main(state, msg)
  t = [classify(20), classify(3), classify(0)]

  nums = [1, 2, 3, 4, 5, 6]
  rej = nums.reject { |n| n % 2 == 0 }
  fnd = nums.find { |n| n > 3 }
  any_gt5 = nums.any? { |n| n > 5 }
  all_pos = nums.all? { |n| n > 0 }
  all_even = nums.all? { |n| n % 2 == 0 }

  ewi = []
  ["a", "b"].each_with_index do |ch, idx|
    ewi << (ch + ":" + idx.to_s)
  end

  sum_init = nums.reduce(10) { |acc, x| acc + x }
  sum_noinit = nums.inject { |acc, x| acc + x }

  h = { "x" => 10, "y" => 20 }
  h_sum = 0
  h_keys = ""
  h.each do |k, v|
    h_keys += k
    h_sum += v
  end

  dbl = ->(x) { x * 2 }
  is_even = ->(x) { x % 2 == 0 }
  p_map = [3, 4].map(&dbl)
  p_sel = nums.select(&is_even)
  p_rej = nums.reject(&is_even)
  t_acc = []
  t_push = ->(i) { t_acc << i }
  3.times(&t_push)

  [t, rej, fnd, any_gt5, all_pos, all_even, ewi, sum_init, sum_noinit, h_sum, h_keys.length, p_map, p_sel, p_rej, t_acc]
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run main");

    assert_eq!(
        out,
        DetachedValue::Array(vec![
            DetachedValue::Array(vec![
                DetachedValue::Str("big".into()),
                DetachedValue::Str("pos".into()),
                DetachedValue::Str("nonpos".into()),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(1).0),
                DetachedValue::Imm(RedValue::from_int(3).0),
                DetachedValue::Imm(RedValue::from_int(5).0),
            ]),
            DetachedValue::Imm(RedValue::from_int(4).0),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_TRUE),
            DetachedValue::Imm(RED_FALSE),
            DetachedValue::Array(vec![
                DetachedValue::Str("a:0".into()),
                DetachedValue::Str("b:1".into()),
            ]),
            DetachedValue::Imm(RedValue::from_int(31).0),
            DetachedValue::Imm(RedValue::from_int(21).0),
            DetachedValue::Imm(RedValue::from_int(30).0),
            DetachedValue::Imm(RedValue::from_int(2).0),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(6).0),
                DetachedValue::Imm(RedValue::from_int(8).0),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(2).0),
                DetachedValue::Imm(RedValue::from_int(4).0),
                DetachedValue::Imm(RedValue::from_int(6).0),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(1).0),
                DetachedValue::Imm(RedValue::from_int(3).0),
                DetachedValue::Imm(RedValue::from_int(5).0),
            ]),
            DetachedValue::Array(vec![
                DetachedValue::Imm(RedValue::from_int(0).0),
                DetachedValue::Imm(RedValue::from_int(1).0),
                DetachedValue::Imm(RedValue::from_int(2).0),
            ]),
        ])
    );
}

#[test]
fn test_closures_survive_inter_turn_cheney_gc_and_warm_red_dust_reload() {
    let dir = TempDir::new("gc_warm");
    let slab = dir.0.join("gc_warm.red.dust");
    let rb_path = dir.0.join("gc_warm.rb");

    let src = r#"
def make_acc(init)
  total = init
  add_fn = ->(n) { total += n }
  read_fn = -> { total }
  [add_fn, read_fn]
end

def main(state, msg)
  if state.nil?
    pair = make_acc(10)
    return { "add" => pair[0], "read" => pair[1], "last" => "" }
  end

  if msg == :read
    return state["read"].call
  end

  # Allocate transient garbage strings/arrays so Cheney GC runs between turns
  junk = ["a", "b", "c"].map { |s| s + "-" + msg.to_s }
  state["add"].call(msg)
  state["last"] = junk.join(",")
  state
end
"#;
    std::fs::write(&rb_path, src).expect("write rb");

    // 1. Multi-turn actor survival across Cheney GC
    {
        let sys = ActorSystem::open(&slab, 128, 1024 * 1024, 2, 2000).expect("open");
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
        let pid = sys.spawn(prog.entry_slot, RED_NIL);
        assert!(sys.send_detached(ActorId(0), pid, DetachedValue::Imm(RED_NIL)));
        for i in 1..=200 {
            assert!(sys.send_detached(
                ActorId(0),
                pid,
                DetachedValue::Imm(RedValue::from_int(i).0)
            ));
        }
        assert!(sys.send_detached(
            ActorId(0),
            pid,
            DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("read")).0)
        ));
        assert!(sys.wait_idle(Duration::from_secs(5)));

        let m = sys.metrics();
        assert!(
            m.gc_collections > 0 && m.gc_objects_reclaimed > 0,
            "expected Cheney GC to collect transient junk, metrics={m:?}"
        );
        let out = sys.actor_detached_state(pid).expect("state");
        // 10 + (1 + 2 + ... + 200) = 10 + 20100 = 20110
        assert_eq!(out, DetachedValue::Imm(RedValue::from_int(20110).0));
    }

    // 2. Cross-process `red build` -> `red run` warm reload on closure script (`cold=0`)
    let warm_src = r#"
def main(state, msg)
  nums = [1, 2, 3, 4]
  f = ->(x) { x * 3 }
  res = nums.map(&f).reject { |n| n < 6 }.reduce(0) { |a, b| a + b }
  res > 10 ? res : 0
end
"#;
    let warm_rb = dir.0.join("warm_closure.rb");
    let warm_slab = dir.0.join("warm_closure.red.dust");
    std::fs::write(&warm_rb, warm_src).expect("write warm rb");

    let red_bin = env!("CARGO_BIN_EXE_red");
    let b_out = Command::new(red_bin)
        .args([
            "build",
            "--slab",
            warm_slab.to_str().unwrap(),
            warm_rb.to_str().unwrap(),
        ])
        .output()
        .expect("red build");
    assert!(
        b_out.status.success(),
        "red build failed: {}",
        String::from_utf8_lossy(&b_out.stderr)
    );

    let r_out = Command::new(red_bin)
        .args([
            "run",
            "--slab",
            warm_slab.to_str().unwrap(),
            warm_rb.to_str().unwrap(),
        ])
        .output()
        .expect("red run");
    let r_stdout = String::from_utf8_lossy(&r_out.stdout);
    let r_stderr = String::from_utf8_lossy(&r_out.stderr);
    assert!(r_out.status.success(), "red run failed: {r_stderr}");
    assert!(
        r_stderr.contains("cold=0"),
        "expected cold=0 on warm reload, stderr:\n{r_stderr}"
    );
    // [3, 6, 9, 12] -> reject(<6) -> [6, 9, 12] -> sum = 27
    assert_eq!(r_stdout.trim(), "27");
}
