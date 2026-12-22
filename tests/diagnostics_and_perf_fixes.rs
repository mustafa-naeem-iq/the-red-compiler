use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use red_compiler::{
    load_ruby_file, load_ruby_program, run_ruby_main, ActorHeap, ActorSystem, CoatQuality,
    DetachedValue, DEFAULT_MAX_ACTOR_OBJECTS, DEFAULT_MAX_ACTOR_WORDS, RED_NIL,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "red_diag_perf_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn time_monotonic_returns_nonzero_immediately_and_increases() {
    let tmp = TempDir::new("mono");
    let sys = ActorSystem::open(tmp.path("s.red.dust"), 64, 1024 * 1024, 1, 50_000).unwrap();
    let src = r#"
ms1 = Time.monotonic_ms
us1 = Time.monotonic_us
ns1 = Time.monotonic_ns
f1 = Time.monotonic_f
i = 0
while i < 50000
  i += 1
end
ms2 = Time.monotonic_ms
us2 = Time.monotonic_us
ns2 = Time.monotonic_ns
f2 = Time.monotonic_f
[ms1, ms2, us1, us2, ns1, ns2, f1, f2]
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).unwrap();
    let out = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(5))
        .expect("monotonic script should succeed");
    let DetachedValue::Array(items) = out else {
        panic!("expected array result, got {out:?}");
    };
    let as_i64 = |dv: &DetachedValue| match dv {
        DetachedValue::Imm(raw) => red_compiler::RedValue(*raw).as_int().unwrap(),
        other => panic!("expected int, got {other:?}"),
    };
    let as_f64 = |dv: &DetachedValue| match dv {
        DetachedValue::Float(f) => *f,
        other => panic!("expected float, got {other:?}"),
    };
    let (ms1, ms2) = (as_i64(&items[0]), as_i64(&items[1]));
    let (us1, us2) = (as_i64(&items[2]), as_i64(&items[3]));
    let (ns1, ns2) = (as_i64(&items[4]), as_i64(&items[5]));
    let (f1, f2) = (as_f64(&items[6]), as_f64(&items[7]));
    assert!(ms1 > 0, "expected non-zero monotonic_ms on first call, got {ms1}");
    assert!(us1 > 0, "expected non-zero monotonic_us on first call, got {us1}");
    assert!(ns1 > 0, "expected non-zero monotonic_ns on first call, got {ns1}");
    assert!(f1 > 0.0, "expected non-zero monotonic_f on first call, got {f1}");
    assert!(ms2 >= ms1);
    assert!(us2 >= us1);
    assert!(ns2 > ns1, "expected ns2 ({ns2}) > ns1 ({ns1})");
    assert!(f2 > f1, "expected f2 ({f2}) > f1 ({f1})");
}

#[test]
fn heap_limits_raised_and_oom_reports_r0003_diagnostic() {
    assert_eq!(DEFAULT_MAX_ACTOR_OBJECTS, 2_097_152);
    assert_eq!(DEFAULT_MAX_ACTOR_WORDS, 65_536);

    let mut heap = ActorHeap::new();
    assert_eq!(heap.max_objects(), DEFAULT_MAX_ACTOR_OBJECTS);
    // Verify well past the old 65,536 cap works without OOM.
    for _ in 0..80_000 {
        heap.alloc_str("x").expect("alloc under 2M cap");
    }
    assert_eq!(heap.object_count(), 80_000);

    // Lower limit on ActorSystem and verify R0003 diagnostic + backtrace + help hint.
    let tmp = TempDir::new("oom");
    let script = tmp.path("oom.rb");
    fs::write(
        &script,
        r#"
def blow_up
  acc = []
  i = 0
  while i < 200
    acc.push("item")
    i += 1
  end
  acc
end
blow_up
"#,
    )
    .unwrap();

    let sys = ActorSystem::open(tmp.path("oom.red.dust"), 64, 1024 * 1024, 1, 50_000).unwrap();
    sys.set_max_heap_objects(32);
    let prog = load_ruby_file(&sys, &script, CoatQuality::Sealed).unwrap();
    let err = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(5))
        .expect_err("should fail with R0003 heap limit exceeded");
    let msg = err.to_string();
    assert!(msg.contains("error[R0003]"), "missing R0003:\n{msg}");
    assert!(
        msg.contains("actor heap limit exceeded"),
        "missing clear OOM message:\n{msg}"
    );
    assert!(msg.contains("stack backtrace:"), "missing backtrace:\n{msg}");
    assert!(msg.contains("blow_up"), "missing blow_up frame:\n{msg}");
    assert!(
        msg.contains("--max-heap-objects"),
        "missing actionable help:\n{msg}"
    );
}

#[test]
fn rust_style_compile_diagnostics_across_require_relative() {
    let tmp = TempDir::new("compile_diag");
    let dep = tmp.path("helper_gem.rb");
    let main_file = tmp.path("main.rb");

    // Put a comment mentioning .unpack earlier to verify comment lines are skipped!
    fs::write(
        &dep,
        "# example: raw.unpack('m0')\nclass Decoder\n  def decode(raw)\n    raw.nonexistent_gem_op(1)\n  end\nend\n",
    )
    .unwrap();
    fs::write(&main_file, "require_relative \"helper_gem\"\nDecoder.new.decode(\"hi\")\n").unwrap();

    let sys = ActorSystem::open(tmp.path("d.red.dust"), 64, 1024 * 1024, 1, 50_000).unwrap();
    let err = load_ruby_file(&sys, &main_file, CoatQuality::Sealed)
        .expect_err("unresolved method should fail");
    let msg = err.to_string();
    assert!(msg.contains("error[E0101]"), "missing E0101:\n{msg}");
    assert!(
        msg.contains("helper_gem.rb:4:"),
        "expected exact required file & line (4), got:\n{msg}"
    );
    assert!(
        msg.contains("raw.nonexistent_gem_op(1)"),
        "missing source line:\n{msg}"
    );
    assert!(msg.contains('^'), "missing caret highlight:\n{msg}");
    assert!(msg.contains("help"), "missing help line:\n{msg}");

    // Lexer E0001
    let lex_err = load_ruby_program(&sys, "x = 1\ny = `bad\n", CoatQuality::Sealed)
        .expect_err("unexpected char should fail");
    let lmsg = lex_err.to_string();
    assert!(lmsg.contains("error[E0001]"), "missing E0001:\n{lmsg}");
    assert!(
        lmsg.contains("unexpected character"),
        "missing original substring:\n{lmsg}"
    );
    assert!(lmsg.contains("line 2"), "missing line 2:\n{lmsg}");
    assert!(lmsg.contains('^'), "missing caret:\n{lmsg}");

    // Parser E0002
    let parse_err = load_ruby_program(&sys, "def broken(a\n  a\nend\n", CoatQuality::Sealed)
        .expect_err("syntax error should fail");
    let pmsg = parse_err.to_string();
    assert!(pmsg.contains("error[E0002]"), "missing E0002:\n{pmsg}");
}

#[test]
fn rust_style_runtime_uncaught_exception_and_backtrace() {
    let tmp = TempDir::new("rt_exc");
    let script = tmp.path("boom.rb");
    fs::write(
        &script,
        r#"
def inner(msg)
  raise msg
end

def outer(msg)
  inner(msg)
end

outer("kaboom from nested frame")
"#,
    )
    .unwrap();

    let sys = ActorSystem::open(tmp.path("b.red.dust"), 64, 1024 * 1024, 1, 50_000).unwrap();
    let prog = load_ruby_file(&sys, &script, CoatQuality::Sealed).unwrap();
    let err = run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(5))
        .expect_err("uncaught raise must return Err, never silently succeed");
    let msg = err.to_string();
    assert!(msg.contains("error[R0020]"), "missing R0020:\n{msg}");
    assert!(
        msg.contains("kaboom from nested frame"),
        "missing actual exception message:\n{msg}"
    );
    assert!(msg.contains("stack backtrace:"), "missing backtrace:\n{msg}");
    assert!(msg.contains("inner"), "missing inner frame:\n{msg}");
    assert!(msg.contains("outer"), "missing outer frame:\n{msg}");
    assert!(msg.contains("boom.rb"), "missing file name:\n{msg}");
}

#[test]
fn dynamic_send_respond_to_hash_each_and_warm_reload() {
    let tmp = TempDir::new("dyn_warm");
    let script = tmp.path("dyn.rb");
    let slab = tmp.path("dyn.red.dust");
    fs::write(
        &script,
        r#"
class Accumulator
  def initialize
    @total = 0
  end
  def add(x)
    @total += x
  end
  def total
    @total
  end
end

class Hub
  def initialize
    @peers = {}
  end
  def attach(peer, m = :add)
    raise "bad peer" unless peer.respond_to?(m)
    @peers[peer] = m
  end
  def notify(*args)
    @peers.each do |k, v|
      k.__send__(v, *args)
    end
  end
end

acc = Accumulator.new
hub = Hub.new
hub.attach(acc, :add)
hub.attach(acc, :add)
i = 0
while i < 1000
  hub.notify(3)
  i += 1
end

# Also test Hash#each iteration directly + Proc#__send__(:call, *args)
h = { "a" => 10, "b" => 20, "c" => 30 }
hsum = 0
h.each do |k, v|
  hsum += v
end

p = ->(a, b) { a + b }
pargs = [7, 5]
pval = p.__send__(:call, *pargs)

# Dynamic string method name fallback
dyn_name = "total"
acc_ok = acc.respond_to?(dyn_name)
acc_no = acc.respond_to?(:nope_xyz)

[acc.__send__(dyn_name), hsum, pval, acc_ok, acc_no]
"#,
    )
    .unwrap();

    // Cold load + run
    let expected = {
        let sys = ActorSystem::open(&slab, 128, 2 * 1024 * 1024, 2, 50_000).unwrap();
        let prog = load_ruby_file(&sys, &script, CoatQuality::Sealed).unwrap();
        assert!(prog.cold_compiled > 0);
        run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(10))
            .expect("cold run should succeed")
    };

    // Warm reload from red.dust (must restore dispatch_table & slot_debug!)
    let warm_res = {
        let sys = ActorSystem::open(&slab, 128, 2 * 1024 * 1024, 2, 50_000).unwrap();
        let prog = load_ruby_file(&sys, &script, CoatQuality::Sealed).unwrap();
        assert_eq!(prog.cold_compiled, 0, "expected warm red.dust hit");
        assert!(prog.warm_hits > 0);
        run_ruby_main(&sys, &prog, DetachedValue::Imm(RED_NIL), Duration::from_secs(10))
            .expect("warm run should succeed with restored dispatch table")
    };

    assert_eq!(expected, warm_res);
    let DetachedValue::Array(items) = warm_res else {
        panic!("expected array result, got {warm_res:?}");
    };
    assert_eq!(items[0].display_string(), "3000");
    assert_eq!(items[1].display_string(), "60");
    assert_eq!(items[2].display_string(), "12");
    assert_eq!(items[3].display_string(), "true");
    assert_eq!(items[4].display_string(), "false");
}

#[test]
fn cli_max_heap_objects_exits_nonzero_with_r0003() {
    let tmp = TempDir::new("cli_oom");
    let script = tmp.path("cli_oom.rb");
    fs::write(
        &script,
        "a = []\ni = 0\nwhile i < 100\n  a.push('x')\n  i += 1\nend\n",
    )
    .unwrap();
    let red_bin = env!("CARGO_BIN_EXE_red");
    let out = Command::new(red_bin)
        .args([
            "run",
            "--max-heap-objects",
            "16",
            script.to_str().unwrap(),
        ])
        .output()
        .expect("spawn red binary");
    assert!(!out.status.success(), "expected non-zero exit code on OOM");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("error[R0003]"), "missing R0003:\n{stderr}");
    assert!(
        stderr.contains("actor heap limit exceeded"),
        "missing OOM text:\n{stderr}"
    );
}
