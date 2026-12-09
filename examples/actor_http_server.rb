# Standalone Ruby HTTP server on kqueue/epoll + RedActor (zero CRuby)
# Run: red run --serve examples/actor_http_server.rb

def on_conn(sock_id, req)
  if req.nil?
    tcp_close(sock_id)
    return sock_id
  end

  if req.include?("/health")
    body = "{\"status\":\"ok\",\"runtime\":\"RedActor\"}"
  else
    body = "Hello from standalone Ruby on RedActor + red.dust!\n"
  end

  resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: " +
         body.length.to_s + "\r\n\r\n" + body
  tcp_write(sock_id, resp)
  tcp_close(sock_id)
  sock_id
end

def main(state, msg)
  sock = tcp_listen(8080, :on_conn)
  puts("listening on 127.0.0.1:" + tcp_local_port(sock).to_s)
  sock
end
