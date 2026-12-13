require_relative "lib/auth"
require_relative "lib/http"

# Production-shaped standalone RedActor edge service:
#   - HTTPS (dynamic libssl on kqueue/epoll) + HTTP/1.1 streaming/chunked framing
#   - HMAC-SHA256 request verification + SHA-256 order digesting
#   - Dirty-I/O SQLite WAL persistence
#   - Brick 3 supervised CRuby & Python Port worker offload
#   - SIGTERM/SIGINT graceful connection drain via `red run --serve`

def send_and_maybe_close(sock_id, resp, keep_alive)
  tcp_write(sock_id, resp)
  if !keep_alive
    tcp_close(sock_id)
  end
end

def handle_async_reply(state, msg)
  sock_id = state["sock"]
  ka = state["keep_alive"]
  tag = msg[0]
  res = msg[1]

  if type_of(res) == 9 && res.has_key?("error")
    send_and_maybe_close(sock_id, http_error_response("502 Bad Gateway", res["error"], ka), ka)
    return state
  end

  if tag == :db_list
    send_and_maybe_close(sock_id, http_json_response("200 OK", { "ok" => true, "orders" => res }, ka), ka)
  elsif tag == :db_insert
    send_and_maybe_close(sock_id, http_json_response("201 Created", { "ok" => true, "inserted" => res }, ka), ka)
  elsif tag == :port_ruby
    send_and_maybe_close(sock_id, http_json_response("200 OK", { "ok" => true, "runtime" => "cruby", "result" => res }, ka), ka)
  elsif tag == :port_python
    send_and_maybe_close(sock_id, http_json_response("200 OK", { "ok" => true, "runtime" => "python", "result" => res }, ka), ka)
  else
    send_and_maybe_close(sock_id, http_error_response("500 Internal Server Error", "unknown async tag", ka), ka)
  end
  state
end

def handle_post_order(state, req, ka)
  sock_id = state["sock"]
  secret = cfg_env("APP_SECRET", "dev-secret")
  headers = req["headers"]
  sig = headers["x-signature"]

  if !verify_hmac(secret, "POST", "/orders", req["body"], sig)
    send_and_maybe_close(sock_id, http_error_response("401 Unauthorized", "invalid hmac signature", ka), ka)
    return state
  end

  payload = begin
    JSON.parse(req["body"])
  rescue => err
    { "error" => err }
  end

  if type_of(payload) != 9 || payload.has_key?("error") || !payload.has_key?("sku") || !payload.has_key?("qty")
    send_and_maybe_close(sock_id, http_error_response("400 Bad Request", "invalid order json", ka), ka)
    return state
  end

  sku = payload["sku"].to_s
  qty = payload["qty"].to_i
  digest = nif_call("crypto_sha256", [sku + ":" + qty.to_s])
  nif_call_async(
    "sqlite_query",
    [1, "INSERT INTO orders (sku, qty, digest) VALUES (?, ?, ?) RETURNING id, sku, qty, digest;", sku, qty, digest],
    :db_insert
  )
  state
end

def route_request(state, req)
  sock_id = state["sock"]
  ka = req["keep_alive"]
  state["keep_alive"] = ka
  method = req["method"]
  path = req["path"]

  if method == "GET" && path == "/health"
    send_and_maybe_close(sock_id, http_json_response("200 OK", { "ok" => true, "service" => "red-edge" }, ka), ka)
    return state
  end

  if method == "GET" && path == "/orders"
    nif_call_async(
      "sqlite_query",
      [1, "SELECT id, sku, qty, digest FROM orders ORDER BY id DESC LIMIT 20;"],
      :db_list
    )
    return state
  end

  if method == "POST" && path == "/orders"
    return handle_post_order(state, req, ka)
  end

  if method == "GET" && path == "/work/ruby"
    q = req["query"]["text"]
    if q.nil?
      q = "hello"
    end
    port_call_async("cruby", "sha256", q, :port_ruby)
    return state
  end

  if method == "GET" && path == "/work/python"
    q = req["query"]["text"]
    if q.nil?
      q = "hello"
    end
    port_call_async("python", "sha256", q, :port_python)
    return state
  end

  if method == "GET" && path == "/work/crash_ruby"
    port_call_async("cruby", "crash", 99, :port_ruby)
    return state
  end

  if method == "GET" && path == "/slow"
    send_after(self_pid, 200, "slow_done")
    return state
  end

  send_and_maybe_close(sock_id, http_error_response("404 Not Found", "not found", ka), ka)
  state
end

def on_conn(state, msg)
  if type_of(state) == 2
    state = { "sock" => state, "buf" => "", "keep_alive" => true }
  end

  sock_id = state["sock"]
  if msg.nil?
    tcp_close(sock_id)
    return state
  end

  if type_of(msg) == 6 && msg == "slow_done"
    tcp_write(sock_id, http_json_response("200 OK", { "ok" => true, "drained" => true }, false))
    tcp_close(sock_id)
    return state
  end

  if type_of(msg) == 8
    return handle_async_reply(state, msg)
  end

  state["buf"] = state["buf"] + msg
  req = http_parse_stream(state["buf"])
  if type_of(req) != 9 || req.has_key?("error")
    tcp_write(sock_id, http_error_response("400 Bad Request", "malformed http request", false))
    tcp_close(sock_id)
    return state
  end

  if !req["complete"]
    return state
  end

  state["buf"] = req["remainder"]
  route_request(state, req)
end

def main(state, msg)
  db_path = cfg_env("APP_DB", "/tmp/red_prod_edge.db")
  db = nif_call("sqlite_open", [db_path])
  nif_call(
    "sqlite_exec",
    [db, "CREATE TABLE IF NOT EXISTS orders (id INTEGER PRIMARY KEY AUTOINCREMENT, sku TEXT NOT NULL, qty INTEGER NOT NULL, digest TEXT NOT NULL);"]
  )

  port = cfg_env("APP_PORT", "8443").to_i
  use_tls = cfg_env("APP_TLS", "0") == "1"
  if use_tls
    cert = cfg_env("APP_CERT", "cert.pem")
    key = cfg_env("APP_KEY", "key.pem")
    sock = tls_listen(port, cert, key, :on_conn)
  else
    sock = tcp_listen(port, :on_conn)
  end

  actual_port = tcp_local_port(sock)
  puts("READY_PORT=#{actual_port}")
  sock
end
