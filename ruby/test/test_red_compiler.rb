# frozen_string_literal: true

require "digest"
require "zlib"
require "tmpdir"
require "open3"

$LOAD_PATH.unshift(File.expand_path("../lib", __dir__))
require "red_compiler"

def assert_eq(expected, actual, msg)
  return if expected == actual

  raise "ASSERTION FAILED (#{msg}): expected #{expected.inspect}, got #{actual.inspect}"
end

class CalcApp
  def calc(a, b)
    (a + b * 2) - 3
  end

  def loop_sum(n, step)
    acc = 0
    i = 0
    while i < n
      acc += step
      i += 1
    end
    acc
  end

  def branch_eval(a, b)
    if a == b
      a + 10
    elsif a < b
      b - a
    else
      a * b
    end
  end

  def leaf_mul(x, y)
    x * y
  end

  def caller_plus_one(x, y)
    leaf_mul(x, y) + 1
  end

  def tiered_fn(a, b)
    a + b + 5
  end
end

class FallbackDemo
  def poly_add(a, b)
    a + b
  end
end

Dir.mktmpdir("red_cruby_test") do |dir|
  slab_path = File.join(dir, "app.redslab")
  engine = RedCompiler::Engine.new(slab_path)

  # 1. Arithmetic, loops, and branches compiled straight from Ruby 4.0.6 ISEQ.
  app = CalcApp.new
  assert_eq(true, engine.compile(CalcApp, :calc, quality: :sealed), "compile calc")
  assert_eq(true, engine.compile(CalcApp, :loop_sum, quality: :sealed), "compile loop_sum")
  assert_eq(true, engine.compile(CalcApp, :branch_eval, quality: :sealed), "compile branch_eval")

  assert_eq(1, app.calc(10, -3), "calc Fixnum")
  assert_eq(3000, app.loop_sum(1000, 3), "loop_sum Fixnum")
  assert_eq(15, app.branch_eval(5, 5), "branch eq")
  assert_eq(7, app.branch_eval(3, 10), "branch lt")
  assert_eq(32, app.branch_eval(8, 4), "branch else")

  # 2. Transparent deopt fallback on String, Float, and Bignum overflow.
  fb = FallbackDemo.new
  assert_eq(true, engine.compile(FallbackDemo, :poly_add, quality: :sealed), "compile poly_add")
  assert_eq(9, fb.poly_add(4, 5), "poly_add Fixnum")
  assert_eq("hello world", fb.poly_add("hello ", "world"), "poly_add String deopt")
  assert_eq(4.0, fb.poly_add(1.5, 2.5), "poly_add Float deopt")
  huge = 1 << 61
  assert_eq(huge + huge, fb.poly_add(huge, huge), "poly_add Bignum overflow deopt")

  # 3. Progressive wall-painting promotion: Dry -> Primer -> Polished -> Sealed.
  assert_eq(:cold, engine.watch(CalcApp, :tiered_fn, primer_at: 2, polished_at: 4, sealed_at: 6), "watch tiered_fn")
  assert_eq(:dry, engine.quality(CalcApp, :tiered_fn), "call 0 dry")
  assert_eq(8, app.tiered_fn(1, 2), "call 1")
  assert_eq(:dry, engine.quality(CalcApp, :tiered_fn), "call 1 dry")
  assert_eq(9, app.tiered_fn(2, 2), "call 2")
  assert_eq(:primer, engine.quality(CalcApp, :tiered_fn), "call 2 primer")
  assert_eq(10, app.tiered_fn(2, 3), "call 3")
  assert_eq(11, app.tiered_fn(3, 3), "call 4")
  assert_eq(:polished, engine.quality(CalcApp, :tiered_fn), "call 4 polished")
  assert_eq(12, app.tiered_fn(3, 4), "call 5")
  assert_eq(13, app.tiered_fn(4, 4), "call 6")
  assert_eq(:sealed, engine.quality(CalcApp, :tiered_fn), "call 6 sealed")
  assert_eq(25, app.tiered_fn(10, 10), "call 7 sealed native")

  # 4. Cross-method inlining + live monkey-patch cascading invalidation.
  assert_eq(true, engine.compile(CalcApp, :leaf_mul, quality: :sealed), "compile leaf_mul")
  assert_eq(true, engine.compile(CalcApp, :caller_plus_one, quality: :sealed), "compile caller_plus_one")
  assert_eq(43, app.caller_plus_one(6, 7), "inlined caller_plus_one before monkey-patch")

  CalcApp.class_eval do
    def leaf_mul(x, y)
      (x * y) + 100
    end
  end

  assert_eq(:dry, engine.quality(CalcApp, :leaf_mul), "leaf_mul invalidated on monkey-patch")
  assert_eq(:dry, engine.quality(CalcApp, :caller_plus_one), "caller_plus_one cascaded on monkey-patch")
  assert_eq(143, app.caller_plus_one(6, 7), "new monkey-patched behavior active immediately")

  # 5. Stdlib C-extension coexistence (Digest, Zlib) + loop speedup check.
  assert_eq(64, Digest::SHA256.hexdigest("red_compiler").length, "Digest C-ext works")
  assert_eq("red_compiler", Zlib::Inflate.inflate(Zlib::Deflate.deflate("red_compiler")), "Zlib C-ext works")

  def_ruby = CalcApp.new
  t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  1000.times { def_ruby.loop_sum(1000, 3) }
  t1 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  puts format("ruby_test: native loop_sum x1000*1000 = %.2f ms", (t1 - t0) * 1000.0)

  # 6. Warm .redslab persistence across a fresh Ruby child process (zero recompilation).
  warm_slab = File.join(dir, "warm.redslab")
  lib_path = File.expand_path("../lib/red_compiler.rb", __dir__)
  child_script = <<~RUBY
    require #{lib_path.inspect}
    class WarmBench
      def loop_sum(n, step)
        acc = 0
        i = 0
        while i < n
          acc += step
          i += 1
        end
        acc
      end
    end
    eng = RedCompiler::Engine.new(#{warm_slab.inspect})
    mode = eng.watch(WarmBench, :loop_sum, primer_at: 2, polished_at: 4, sealed_at: 6)
    res = WarmBench.new.loop_sum(500, 4)
    raise "bad result \#{res}" unless res == 2000
    if ARGV[0] == "warm_up"
      5.times { WarmBench.new.loop_sum(500, 4) }
    end
    puts "\#{mode}:\#{eng.quality(WarmBench, :loop_sum)}"
    eng.close
  RUBY

  out1, st1 = Open3.capture2("ruby", "-e", child_script, "warm_up")
  raise "child 1 failed: #{out1}" unless st1.success?
  assert_eq("cold:sealed", out1.strip, "child 1 seals warm.redslab")

  out2, st2 = Open3.capture2("ruby", "-e", child_script, "verify_warm")
  raise "child 2 failed: #{out2}" unless st2.success?
  assert_eq("warm:sealed", out2.strip, "child 2 boots directly warm:sealed from .redslab")

  # 7. Atomic hot-swap bucket compaction shrinks superseded .redslab & ExecArena.
  5.times do |i|
    CalcApp.class_eval("def tiered_fn(a, b); a + b + #{i + 10}; end")
    assert_eq(true, engine.compile(CalcApp, :tiered_fn, quality: :sealed), "recompile tiered_fn #{i}")
  end
  stats = engine.compact
  raise "expected reclaimed_buckets > 0, got #{stats[:reclaimed_buckets]}" unless stats[:reclaimed_buckets] > 0
  raise "expected slab shrink: #{stats.inspect}" unless stats[:slab_bytes_after] < stats[:slab_bytes_before]
  raise "expected arena shrink: #{stats.inspect}" unless stats[:arena_bytes_after] < stats[:arena_bytes_before]
  assert_eq(34, app.tiered_fn(10, 10), "tiered_fn after compact")
  assert_eq(3000, app.loop_sum(1000, 3), "loop_sum still alive after compact")

  engine.close
end

puts "ALL RUBY 4.0.6 CRUBY TESTS PASSED!"
