# frozen_string_literal: true

require "json"
require "digest"

$stdin.binmode
$stdout.binmode
$stdout.sync = true

if ARGV[0] && File.exist?(ARGV[0])
  load ARGV[0]
end

if ENV["RED_DUST_PATH"] && !ENV["RED_DUST_PATH"].empty?
  lib_rc = File.expand_path("../ruby/lib/red_compiler.rb", __dir__)
  require lib_rc if File.exist?(lib_rc)
end

loop do
  hdr = $stdin.read(4)
  break if hdr.nil? || hdr.bytesize < 4

  len = hdr.unpack1("V")
  raw = $stdin.read(len)
  break if raw.nil? || raw.bytesize < len

  resp = begin
    req = JSON.parse(raw)
    op = req["op"]
    payload = req["payload"]

    val = case op
    when "ping"
      { "pong" => payload, "pid" => Process.pid, "ruby" => RUBY_VERSION }
    when "sha256"
      Digest::SHA256.hexdigest(payload.to_s)
    when "regex_match"
      pat = Regexp.new(payload["pattern"].to_s)
      m = pat.match(payload["text"].to_s)
      m ? m.to_a : []
    when "sleep_ms"
      sleep(payload.to_f / 1000.0)
      { "slept_ms" => payload }
    when "crash"
      exit!(payload.is_a?(Integer) ? payload : 99)
    else
      if respond_to?(:handle_port_op, true)
        handle_port_op(op, payload)
      else
        raise "unknown op: #{op}"
      end
    end

    { "ok" => true, "value" => val }
  rescue StandardError => e
    { "ok" => false, "error" => "#{e.class}: #{e.message}" }
  end

  out = JSON.generate(resp).b
  $stdout.write([out.bytesize].pack("V"))
  $stdout.write(out)
  $stdout.flush
end
