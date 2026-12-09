# frozen_string_literal: true

require "socket"
require "tmpdir"
require "fileutils"

ROOT = File.expand_path("../..", __dir__)
RED_BIN = File.join(ROOT, "target", "release", "red")
abort "Missing release binary #{RED_BIN}; run cargo build --release --bin red" unless File.exist?(RED_BIN)

def free_port
  srv = TCPServer.new("127.0.0.1", 0)
  port = srv.addr[1]
  srv.close
  port
end

def wait_for_port(port, timeout_s = 5.0)
  deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + timeout_s
  loop do
    begin
      s = TCPSocket.new("127.0.0.1", port)
      s.close
      return true
    rescue Errno::ECONNREFUSED, Errno::EADDRNOTAVAIL
      raise "Timed out waiting for 127.0.0.1:#{port}" if Process.clock_gettime(Process::CLOCK_MONOTONIC) > deadline
      sleep 0.02
    end
  end
end

def run_load(port, concurrency:, total_requests:)
  per_thread = total_requests / concurrency
  t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  threads = Array.new(concurrency) do
    Thread.new do
      per_thread.times do
        s = TCPSocket.new("127.0.0.1", port)
        s.write("GET /items HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        resp = s.read
        s.close
        raise "Unexpected HTTP response: #{resp.inspect}" unless resp.include?("1:red-ir:10")
      end
    end
  end
  threads.each(&:join)
  Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0
end

def stop_child(pid)
  return unless pid

  Process.kill("TERM", pid)
  Process.wait(pid)
rescue Errno::ESRCH, Errno::ECHILD
  nil
end

tmpdir = Dir.mktmpdir("red_http_sqlite_bench_")
begin
  db_path = File.join(tmpdir, "bench.sqlite3")
  red_port = free_port
  cruby_port = free_port

  helpers_dir = File.join(tmpdir, "lib")
  FileUtils.mkdir_p(helpers_dir)
  FileUtils.cp(File.join(ROOT, "examples", "lib", "http_helpers.rb"), File.join(helpers_dir, "http_helpers.rb"))

  red_server_rb = File.join(tmpdir, "red_server.rb")
  slab_path = File.join(tmpdir, "red_server.red.dust")
  File.write(red_server_rb, <<~RUBY)
    require_relative "lib/http_helpers"

    def on_conn(state, msg)
      if state == 0
        return 0
      end

      if state < 0
        sock_id = -state
        rows = msg[1]
        body = format_sqlite_rows(rows)
        tcp_write(sock_id, http_ok(body))
        tcp_close(sock_id)
        return 0
      end

      sock_id = state
      if msg.nil?
        tcp_close(sock_id)
        return 0
      end

      if msg.include?("/items")
        nif_call_async("sqlite_query", [1, "SELECT id, name, qty FROM items ORDER BY id ASC;"], :db_done)
        return -sock_id
      end

      tcp_write(sock_id, http_ok("ok\\n"))
      tcp_close(sock_id)
      0
    end

    def main(state, msg)
      db = nif_call("sqlite_open", ["#{db_path}"])
      nif_call("sqlite_exec", [db, "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);"])
      nif_call("sqlite_exec", [db, "INSERT OR IGNORE INTO items (id, name, qty) VALUES (1, 'red-ir', 10), (2, 'red-dust', 25);"])
      tcp_listen(#{red_port}, :on_conn)
    end
  RUBY

  cruby_server_rb = File.join(tmpdir, "cruby_server.rb")
  File.write(cruby_server_rb, <<~'RUBY')
    require "socket"
    require "fiddle"

    port = Integer(ARGV[0])
    db_path = ARGV[1]

    lib = Fiddle.dlopen("/usr/lib/libsqlite3.dylib")
    fn_open = Fiddle::Function.new(lib["sqlite3_open_v2"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT, Fiddle::TYPE_VOIDP], Fiddle::TYPE_INT)
    fn_busy = Fiddle::Function.new(lib["sqlite3_busy_timeout"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT], Fiddle::TYPE_INT)
    fn_exec = Fiddle::Function.new(lib["sqlite3_exec"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP], Fiddle::TYPE_INT)
    fn_prep = Fiddle::Function.new(lib["sqlite3_prepare_v2"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT, Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP], Fiddle::TYPE_INT)
    fn_step = Fiddle::Function.new(lib["sqlite3_step"], [Fiddle::TYPE_VOIDP], Fiddle::TYPE_INT)
    fn_col_i = Fiddle::Function.new(lib["sqlite3_column_int64"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT], Fiddle::TYPE_LONG_LONG)
    fn_col_t = Fiddle::Function.new(lib["sqlite3_column_text"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT], Fiddle::TYPE_VOIDP)
    fn_fin = Fiddle::Function.new(lib["sqlite3_finalize"], [Fiddle::TYPE_VOIDP], Fiddle::TYPE_INT)

    pp_db = Fiddle::Pointer.malloc(Fiddle::SIZEOF_VOIDP)
    fn_open.call(db_path, pp_db, 0x00010006, nil)
    db = pp_db[0, Fiddle::SIZEOF_VOIDP].unpack1("Q")
    fn_busy.call(db, 5000)
    fn_exec.call(db, "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;", nil, nil, nil)
    fn_exec.call(db, "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);", nil, nil, nil)
    fn_exec.call(db, "INSERT OR IGNORE INTO items (id, name, qty) VALUES (1, 'red-ir', 10), (2, 'red-dust', 25);", nil, nil, nil)
    db_mu = Mutex.new

    srv = TCPServer.new("127.0.0.1", port)
    trap("TERM") { srv.close rescue nil; exit 0 }

    sql = "SELECT id, name, qty FROM items ORDER BY id ASC;"
    loop do
      sock = srv.accept
      Thread.new(sock) do |c|
        begin
          req = c.readpartial(4096)
          body = +""
          if req.include?("/items")
            db_mu.synchronize do
              pp_stmt = Fiddle::Pointer.malloc(Fiddle::SIZEOF_VOIDP)
              fn_prep.call(db, sql, sql.bytesize, pp_stmt, nil)
              stmt = pp_stmt[0, Fiddle::SIZEOF_VOIDP].unpack1("Q")
              begin
                while fn_step.call(stmt) == 100
                  id = fn_col_i.call(stmt, 0)
                  name = fn_col_t.call(stmt, 1).to_s
                  qty = fn_col_i.call(stmt, 2)
                  body << "#{id}:#{name}:#{qty}\n"
                end
              ensure
                fn_fin.call(stmt)
              end
            end
          else
            body << "ok\n"
          end
          c.write("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: #{body.bytesize}\r\n\r\n#{body}")
        ensure
          c.close rescue nil
        end
      end
    end
  RUBY

  # Pre-build Warm red.dust once via `red build`
  system(RED_BIN, "build", "--slab", slab_path, red_server_rb, out: File::NULL, err: File::NULL) || raise("red build failed")

  concurrency = 8
  total_reqs = 400

  cruby_pid = nil
  red_pid = nil

  cruby_elapsed = begin
    cruby_pid = spawn("ruby", "--yjit", cruby_server_rb, cruby_port.to_s, db_path, out: File::NULL, err: File::NULL)
    wait_for_port(cruby_port)
    run_load(cruby_port, concurrency: concurrency, total_requests: 80) # YJIT warmup
    run_load(cruby_port, concurrency: concurrency, total_requests: total_reqs)
  ensure
    stop_child(cruby_pid)
  end

  red_elapsed = begin
    red_pid = spawn(RED_BIN, "run", "--serve", "--workers", "4", "--slab", slab_path, red_server_rb, out: File::NULL, err: File::NULL)
    wait_for_port(red_port)
    run_load(red_port, concurrency: concurrency, total_requests: 80) # warmup
    run_load(red_port, concurrency: concurrency, total_requests: total_reqs)
  ensure
    stop_child(red_pid)
  end

  cruby_rps = total_reqs / cruby_elapsed
  red_rps = total_reqs / red_elapsed
  puts format("Benchmark: %d concurrent HTTP + SQLite GET /items requests (%d client threads)", total_reqs, concurrency)
  puts format("  CRuby 4.0.6 (--yjit + TCPServer + Fiddle libsqlite3): %6.2f ms (%7.1f req/s)", cruby_elapsed * 1000.0, cruby_rps)
  puts format("  Standalone red (Warm red.dust + kqueue + Dirty-I/O):   %6.2f ms (%7.1f req/s, %.2fx)", red_elapsed * 1000.0, red_rps, red_rps / cruby_rps)
ensure
  FileUtils.rm_rf(tmpdir)
end
