# frozen_string_literal: true

require "open3"
require "tmpdir"

LIB_PATH = File.expand_path("../lib/red_compiler.rb", __dir__)
ACTORS = 2_000
ITERS = 2_000
EXPECTED_SUM = ACTORS * ITERS * 3

WORKLOAD_CODE = <<~RUBY
  class ActorWork
    def step(state, n)
      acc = state
      i = 0
      while i < n
        acc += 3
        i += 1
      end
      acc
    end
  end
RUBY

def run_child(flag, script, *args)
  cmd = ["ruby"]
  cmd << flag unless flag.nil? || flag.empty?
  cmd.push("-e", script, *args)
  out, err, st = Open3.capture3(*cmd)
  raise "child failed (#{cmd.join(' ')}):\n#{out}\n#{err}" unless st.success?

  parts = out.strip.split(",")
  {
    total_ms: parts[0].to_f,
    steady_ms: parts[1].to_f,
    sum: parts[2].to_i
  }
end

seq_script = <<~RUBY
  #{WORKLOAD_CODE}
  w = ActorWork.new
  t_all0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  10.times { w.step(0, #{ITERS}) }
  t_steady0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  total = 0
  #{ACTORS}.times { total += w.step(0, #{ITERS}) }
  t1 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  raise "bad total \#{total}" unless total == #{EXPECTED_SUM}
  puts format("%.3f,%.3f,%d", (t1 - t_all0) * 1000.0, (t1 - t_steady0) * 1000.0, total)
RUBY

Dir.mktmpdir("red_actor_bench") do |dir|
  slab_path = File.join(dir, "actors.red.dust")

  actor_script = <<~RUBY
    require #{LIB_PATH.inspect}
    #{WORKLOAD_CODE}
    mode_arg = ARGV[0]
    t_all0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    sys = RedCompiler::ActorSystem.new(#{slab_path.inspect}, workers: 4, reductions: 5000)
    compile_res = sys.compile(ActorWork, :step, quality: :sealed)
    raise "expected \#{mode_arg} got \#{compile_res}" unless compile_res.to_s == mode_arg

    pids = Array.new(#{ACTORS}) { sys.spawn(ActorWork, :step, 0) }
    t_steady0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    pids.each { |pid| sys.send(pid, #{ITERS}) }
    raise "actor system timeout" unless sys.wait_idle(timeout_ms: 15_000)
    total = pids.sum { |pid| sys.state(pid) }
    t1 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    raise "bad total \#{total}" unless total == #{EXPECTED_SUM}
    sys.close
    puts format("%.3f,%.3f,%d", (t1 - t_all0) * 1000.0, (t1 - t_steady0) * 1000.0, total)
  RUBY

  cruby = run_child("--disable-yjit", seq_script)
  yjit = run_child("--yjit", seq_script)
  actors_cold = run_child("", actor_script, "compiled")
  actors_warm = run_child("", actor_script, "warm")

  puts "Benchmark: #{ACTORS} concurrent Ruby actors x #{ITERS} iterations each (#{ACTORS * ITERS} total ops, 4 M1 workers)"
  puts format("  %-30s | %10s | %10s | %s", "Engine", "Total (ms)", "Steady (ms)", "vs CRuby (Steady)")
  puts "  -------------------------------+------------+------------+------------------"
  [
    ["CRuby (--disable-yjit, 1 core)", cruby],
    ["YJIT (--yjit, 1 core)", yjit],
    ["RedActor (Cold, 4 cores)", actors_cold],
    ["RedActor (Warm red.dust, 4c)", actors_warm]
  ].each do |label, r|
    speedup = cruby[:steady_ms] / r[:steady_ms]
    puts format("  %-30s | %10.2f | %10.2f | %6.2fx", label, r[:total_ms], r[:steady_ms], speedup)
  end
end
