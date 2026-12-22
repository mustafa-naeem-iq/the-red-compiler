# Red Standard Library — HTTP / Web response & routing helpers
# Pure Ruby compiled to portable `stdlib.red.pkg` (ADR-020 / ADR-022).

def red_http_response(status, reason, content_type, body)
  "HTTP/1.1 #{status} #{reason}\r\nContent-Type: #{content_type}\r\nConnection: close\r\nContent-Length: #{body.length}\r\n\r\n#{body}"
end

def red_http_ok(body)
  red_http_response(200, "OK", "text/plain", body)
end

def red_http_json(status, reason, payload)
  body = JSON.generate(payload)
  red_http_response(status, reason, "application/json", body)
end

def red_http_created(payload)
  red_http_json(201, "Created", payload)
end

def red_http_bad_request(msg)
  red_http_response(400, "Bad Request", "text/plain", msg)
end

def red_http_not_found(msg)
  red_http_response(404, "Not Found", "text/plain", msg)
end

def red_http_server_error(msg)
  red_http_response(500, "Internal Server Error", "text/plain", msg)
end

def red_http_send_and_close(sock_id, raw_response)
  tcp_write(sock_id, raw_response)
  tcp_close(sock_id)
end

def red_http_route_match(req, method, path)
  return false if req.nil?
  req.start_with?("#{method} #{path} ") || req.start_with?("#{method} #{path}?")
end

def red_http_request_path(req)
  return "/" if req.nil?
  lines = req.split("\r\n")
  return "/" if lines.length == 0
  parts = lines[0].split(" ")
  return "/" if parts.length < 2
  parts[1]
end
