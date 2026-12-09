require_relative "lib/http_helpers"

# Standalone Ruby HTTP + Async Dirty-I/O SQLite server on kqueue/epoll + RedActor
# Run: red run --serve --workers 4 examples/http_sqlite_server.rb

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

  tcp_write(sock_id, http_ok("ok\n"))
  tcp_close(sock_id)
  0
end

def main(state, msg)
  db = nif_call("sqlite_open", ["/tmp/red_http_sqlite_demo.db"])
  nif_call("sqlite_exec", [db, "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);"])
  nif_call("sqlite_exec", [db, "INSERT OR IGNORE INTO items (id, name, qty) VALUES (1, 'red-ir', 10), (2, 'red-dust', 25);"])
  sock = tcp_listen(8088, :on_conn)
  puts("http+sqlite listening on 127.0.0.1:#{tcp_local_port(sock)} (sqlite #{nif_call("sqlite_version")})")
  sock
end
