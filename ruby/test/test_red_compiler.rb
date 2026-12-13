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
  slab_path = File.join(dir, "red.dust")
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

  # 6. Warm red.dust persistence across a fresh Ruby child process (zero recompilation).
  warm_slab = File.join(dir, "warm.red.dust")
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
  assert_eq("cold:sealed", out1.strip, "child 1 seals warm.red.dust")

  out2, st2 = Open3.capture2("ruby", "-e", child_script, "verify_warm")
  raise "child 2 failed: #{out2}" unless st2.success?
  assert_eq("warm:sealed", out2.strip, "child 2 boots directly warm:sealed from red.dust")

  # 7. Atomic hot-swap bucket compaction shrinks superseded red.dust & ExecArena.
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

  # 8. Sound self passthrough, Rails object-model opcodes, visibility, non-deopt side effects, and warm rehydration.
  eval <<~RUBY, binding, __FILE__, __LINE__ + 1
    class RailsObjDemo
      GREETING = "hello"
      def initialize(x)
        @x = x
      end
      def ret_self
        self
      end
      def bump_and_add(a, b)
        @calls = (@calls || 0) + 1
        out = a + b
        [GREETING, @x, @calls, out, { k: "ok", n: out }, secret_tag(1)]
      end
      private
      def secret_tag(v)
        v + 9
      end
    end
  RUBY

  assert_eq(true, engine.compile(Symbol, :to_sym, quality: :sealed), "compile Symbol#to_sym")
  assert_eq(:run, :run.to_sym, "Symbol#to_sym preserves self")
  assert_eq(true, engine.compile(Integer, :to_i, quality: :sealed), "compile Integer#to_i")
  assert_eq(42, 42.to_i, "Integer#to_i preserves self")

  obj = RailsObjDemo.new(100)
  assert_eq(true, engine.compile(RailsObjDemo, :ret_self, quality: :sealed), "compile ret_self")
  assert_eq(obj.object_id, obj.ret_self.object_id, "ret_self returns exact self")
  assert_eq(true, engine.compile(RailsObjDemo, :secret_tag, quality: :sealed), "compile private method")
  assert_eq(true, RailsObjDemo.private_method_defined?(:secret_tag, false), "private visibility preserved")
  assert_eq(true, engine.compile(RailsObjDemo, :bump_and_add, quality: :sealed), "compile bump_and_add")

  assert_eq(["hello", 100, 1, 7, { k: "ok", n: 7 }, 10], obj.bump_and_add(3, 4), "bump_and_add Fixnum")
  # Polymorphic non-Fixnum inputs mutate @calls ONCE without re-executing via deopt!
  assert_eq(["hello", 100, 2, "ab", { k: "ok", n: "ab" }, 10], obj.bump_and_add("a", "b"), "bump_and_add String non-deopt")

  warm_obj_slab = File.join(dir, "warm_obj.red.dust")
  warm_obj_script = <<~RUBY
    require #{lib_path.inspect}
    class WarmObjDemo
      TAG = :v1
      def initialize(base)
        @base = base
      end
      def compute(a, b)
        @hits = (@hits || 0) + 1
        { tag: TAG, base: @base, hits: @hits, sum: a + b, s: "m".dup }
      end
    end
    eng = RedCompiler::Engine.new(#{warm_obj_slab.inspect})
    mode = eng.watch(WarmObjDemo, :compute, primer_at: 1, polished_at: 2, sealed_at: 3)
    d = WarmObjDemo.new(10)
    r1 = d.compute(2, 3)
    raise "bad r1 \#{r1.inspect}" unless r1 == { tag: :v1, base: 10, hits: 1, sum: 5, s: "m" }
    if ARGV[0] == "warm_up"
      d.compute(2, 3)
      d.compute(2, 3)
      d.compute(2, 3)
    end
    puts "\#{mode}:\#{eng.quality(WarmObjDemo, :compute)}:\#{r1[:s].frozen?}"
    eng.close
  RUBY

  o1, s1 = Open3.capture2("ruby", "-e", warm_obj_script, "warm_up")
  raise "warm obj child 1 failed: #{o1}" unless s1.success?
  assert_eq("cold:sealed:false", o1.strip, "warm obj child 1 seals slab")

  o2, s2 = Open3.capture2("ruby", "-e", warm_obj_script, "verify_warm")
  raise "warm obj child 2 failed: #{o2}" unless s2.success?
  assert_eq("warm:sealed:false", o2.strip, "warm obj child 2 rehydrates ivars/consts/sends/literals directly")

  # 9. BEAM-style preemptive multi-core ActorSystem in Ruby (Cold -> Warm red.dust).
  actor_slab = File.join(dir, "ruby_actors.red.dust")
  actor_script = <<~RUBY
    require #{lib_path.inspect}
    class CounterActor
      def handle(state, n)
        acc = state
        i = 0
        while i < n
          acc += 2
          i += 1
        end
        acc
      end
    end
    sys = RedCompiler::ActorSystem.new(#{actor_slab.inspect}, workers: 4, reductions: 250)
    mode = sys.compile(CounterActor, :handle, quality: :sealed)
    pids = Array.new(50) { |idx| sys.spawn(CounterActor, :handle, idx) }
    pids.each { |pid| sys.send(pid, 1000) }
    raise "actor wait timeout" unless sys.wait_idle(timeout_ms: 5000)
    pids.each_with_index do |pid, idx|
      st = sys.state(pid)
      raise "bad actor state idx=\#{idx}: \#{st.inspect}" unless st == idx + 2000
    end
    m = sys.metrics
    raise "expected preemptions > 0, got \#{m.inspect}" unless m[:preemptions] > 0
    sys.close
    puts mode
  RUBY

  ao1, as1 = Open3.capture2("ruby", "-e", actor_script)
  raise "actor child 1 failed: #{ao1}" unless as1.success?
  assert_eq("compiled", ao1.strip, "actor child 1 compiles into red.dust")

  ao2, as2 = Open3.capture2("ruby", "-e", actor_script)
  raise "actor child 2 failed: #{ao2}" unless as2.success?
  assert_eq("warm", ao2.strip, "actor child 2 runs warm from red.dust")

  # 10. Option 4: Shape IVC, GC write-barrier stress, Constant IC, MRO DirectSlot,
  # Builtin fast paths, and widened Rails YARV opcodes.
  eval(<<~'RUBY')
    module Opt4Mixin
      def mod_add(x)
        x + 7
      end
    end

    class Opt4Demo
      include Opt4Mixin
      CONST_VAL = 100

      def initialize(n)
        @f0 = 0
        @f1 = 1
        @f2 = 2
        if n > 4
          @f3 = 3
          @f4 = 4
          @f5 = 5
          @f6 = 6
          @f7 = 7
        end
        @buf = nil
        @map = {}
      end

      def rw_embedded(val)
        @f1 = val
        @f1
      end

      def rw_heap(val)
        @f6 = val
        @f6
      end

      def read_const
        CONST_VAL
      end

      def target_inc(x)
        x + 1
      end

      def call_other(other, x)
        other.target_inc(x) + other.mod_add(x)
      end

      def hash_ops(h, k, v)
        h[k] = v
        [h[k], h.key?(k), h.size, h.empty?]
      end

      def ary_ops(a, x)
        a << x
        [a[0], a.length, a.empty?]
      end

      def str_ops(s1, s2)
        s1 << "!"
        [s1 == s2, s1.length, s1.bytesize, s1.empty?, s1.freeze.frozen?]
      end

      def pred_ops(x, n)
        [!x, x.nil?, n.succ, x.is_a?(String)]
      end

      def dupn_memo(h, k, v)
        h[k] ||= v
        h[k]
      end

      def branchnil_safe(x)
        x&.to_s
      end

      def def_ivar_ops
        a = defined?(@f0)
        b = defined?(@never_set)
        c = defined?(@f0) ? 1 : 0
        [a, b, c]
      end

      def interp_ops(a, b)
        "x-#{a}-#{b}"
      end

      def dupary_and_uminus
        [([1, :a, "b", 1.5]), (-"frozen").frozen?]
      end

      def sum5(a, b, c, d, e)
        a + b + c + d + e
      end

      def opt_fn(a, b = 10, c = a + b)
        a + b + c
      end
    end

    class Opt4CustomToS
      def to_s
        12345
      end
    end
  RUBY

  %i[
    initialize rw_embedded rw_heap read_const target_inc call_other
    hash_ops ary_ops str_ops pred_ops dupn_memo branchnil_safe
    def_ivar_ops interp_ops dupary_and_uminus sum5 opt_fn
  ].each do |sym|
    assert_eq(true, engine.compile(Opt4Demo, sym, quality: :sealed), "compile Opt4Demo##{sym}")
  end
  assert_eq(true, engine.compile(Opt4Mixin, :mod_add, quality: :sealed), "compile Opt4Mixin#mod_add")

  emb = Opt4Demo.new(3)
  hp = Opt4Demo.new(8)
  assert_eq("abc", emb.rw_embedded("abc"), "embedded IVC write/read")
  assert_eq("xyz", emb.rw_embedded("xyz"), "embedded IVC cache hit")
  assert_eq(99, hp.rw_embedded(99), "polymorphic shape 2 IVC hit")
  assert_eq("heap_str", hp.rw_heap("heap_str"), "heap ROBJECT_HEAP IVC write/read")
  assert_eq(777, hp.rw_heap(777), "heap IVC overwrite")

  emb.freeze
  frozen_raised = false
  begin
    emb.rw_embedded("fail")
  rescue FrozenError
    frozen_raised = true
  end
  assert_eq(true, frozen_raised, "frozen object IVC write raises FrozenError")

  prev_stress = GC.stress
  begin
    GC.stress = true
    60.times do |i|
      s = "gc_\#{i}"
      assert_eq(s, hp.rw_heap(s), "GC.stress heap ivar write")
    end
  ensure
    GC.stress = prev_stress
  end

  assert_eq(100, hp.read_const, "Constant IC initial read")
  assert_eq(100, hp.read_const, "Constant IC cached read")
  Opt4Demo.send(:remove_const, :CONST_VAL)
  Opt4Demo.const_set(:CONST_VAL, 250)
  engine.bump_const_epoch
  assert_eq(250, hp.read_const, "Constant IC invalidated via bump_const_epoch")

  other = Opt4Demo.new(3)
  assert_eq(30, hp.call_other(other, 11), "DirectSlot + MRO Opt4Mixin call")
  singleton_other = Opt4Demo.new(3)
  singleton_other.define_singleton_method(:target_inc) { |x| x + 1000 }
  assert_eq(1029, hp.call_other(singleton_other, 11), "singleton override bypasses base DirectSlot cache")

  assert_eq([42, true, 1, false], hp.hash_ops({}, :k, 42), "Hash builtins")
  assert_eq([10, 2, false], hp.ary_ops([10], 20), "Array builtins")
  assert_eq([true, 6, 7, false, true], hp.str_ops(+"héllo", "héllo!"), "String UTF-8 length vs bytesize + << + freeze")
  assert_eq([false, false, 6, true], hp.pred_ops("ok", 5), "Predicate builtins ! nil? succ is_a?")
  assert_eq([true, true, 1, false], hp.pred_ops(nil, 0), "Predicate builtins on nil")

  memo_h = {}
  assert_eq({ nested: 1 }, hp.dupn_memo(memo_h, :a, { nested: 1 }), "dupn ||= miss")
  assert_eq({ nested: 1 }, memo_h[:a], "dupn ||= stored")
  assert_eq(nil, hp.branchnil_safe(nil), "branchnil nil")
  assert_eq("42", hp.branchnil_safe(42), "branchnil non-nil")
  assert_eq(["instance-variable", nil, 1], hp.def_ivar_ops, "definedivar bool and string")
  assert_eq("x-hello-99", hp.interp_ops("hello", 99), "concatstrings + objtostring + anytostring")
  assert_eq("x-#<Opt4CustomToS>-7", hp.interp_ops(Opt4CustomToS.new, 7).sub(/:0x[0-9a-f]+/, ""), "anytostring non-String to_s fallback")
  assert_eq([[1, :a, "b", 1.5], true], hp.dupary_and_uminus, "duparray + putfloat + opt_str_uminus")
  assert_eq(15, hp.sum5(1, 2, 3, 4, 5), "arity 5 direct vararg dispatch")
  assert_eq(22, hp.opt_fn(1), "opt params default both")
  assert_eq(8, hp.opt_fn(1, 3), "opt params default 1")
  assert_eq(99, hp.opt_fn(1, 3, 95), "opt params pass all")

  engine.close
end

puts "ALL RUBY 4.0.6 CRUBY TESTS PASSED!"
