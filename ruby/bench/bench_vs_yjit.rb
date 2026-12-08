# frozen_string_literal: true

require "open3"
require "tmpdir"

LIB_PATH = File.expand_path("../lib/red_compiler.rb", __dir__)
CALLS = 1000
LOOP_N = 5000
STEP = 3
EXPECTED_TOTAL = CALLS * LOOP_N * STEP

WORKLOAD_CODE = <<~RUBY
  class BenchKernel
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
RUBY

def run_child(flag, script, *args)
  cmd = ["ruby"]
  cmd << flag unless flag.nil? || flag.empty?
  cmd.push("-e", script, *args)
  out, st = Open3.capture2(*cmd)
  raise "child failed (#{cmd.join(' ')}): #{out}" unless st.success?

  parts = out.strip.split(",")
  {
    total_ms: parts[0].to_f,
    steady_ms: parts[1].to_f,
    sum: parts[2].to_i
  }
end

cruby_script = <<~RUBY
  #{WORKLOAD_CODE}
  k = BenchKernel.new
  t_all0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  10.times { k.loop_sum(#{LOOP_N}, #{STEP}) }
  t_steady0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  sum = 0
  #{CALLS}.times { sum += k.loop_sum(#{LOOP_N}, #{STEP}) }
  t1 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  raise "bad sum \#{sum}" unless sum == #{EXPECTED_TOTAL}
  puts format("%.3f,%.3f,%d", (t1 - t_all0) * 1000.0, (t1 - t_steady0) * 1000.0, sum)
RUBY

Dir.mktmpdir("red_bench") do |dir|
  slab_path = File.join(dir, "bench.redslab")

  red_script = <<~RUBY
    require #{LIB_PATH.inspect}
    #{WORKLOAD_CODE}
    k = BenchKernel.new
    t_all0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    eng = RedCompiler::Engine.new(#{slab_path.inspect})
    mode = eng.watch(BenchKernel, :loop_sum, primer_at: 2, polished_at: 4, sealed_at: 6)
    10.times { k.loop_sum(#{LOOP_N}, #{STEP}) }
    t_steady0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    sum = 0
    #{CALLS}.times { sum += k.loop_sum(#{LOOP_N}, #{STEP}) }
    t1 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    raise "bad sum \#{sum}" unless sum == #{EXPECTED_TOTAL}
    raise "expected mode ARGV[0]=\#{ARGV[0]} got \#{mode}" unless mode.to_s == ARGV[0]
    eng.close
    puts format("%.3f,%.3f,%d", (t1 - t_all0) * 1000.0, (t1 - t_steady0) * 1000.0, sum)
  RUBY

  cruby = run_child("--disable-yjit", cruby_script)
  yjit = run_child("--yjit", cruby_script)
  red_cold = run_child("", red_script, "cold")
  red_warm = run_child("", red_script, "warm")

  puts "Benchmark: loop_sum(#{LOOP_N}, #{STEP}) x #{CALLS} (#{CALLS * LOOP_N} iterations)"
  puts format("  %-26s | %10s | %10s | %s", "Engine", "Total (ms)", "Steady (ms)", "vs CRuby (Steady)")
  puts "  ---------------------------+------------+------------+------------------"
  [
    ["CRuby (--disable-yjit)", cruby],
    ["YJIT (--yjit)", yjit],
    ["RedCompiler (Cold)", red_cold],
    ["RedCompiler (Warm .redslab)", red_warm]
  ].each do |label, r|
    speedup = cruby[:steady_ms] / r[:steady_ms]
    puts format("  %-26s | %10.2f | %10.2f | %6.2fx", label, r[:total_ms], r[:steady_ms], speedup)
  end
end
