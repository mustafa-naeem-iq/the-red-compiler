def http_json_response(status_line, data, keep_alive)
  body = JSON.generate(data)
  conn_hdr = if keep_alive
    "keep-alive"
  else
    "close"
  end
  "HTTP/1.1 " + status_line +
    "\r\nContent-Type: application/json" +
    "\r\nContent-Length: " + body.length.to_s +
    "\r\nConnection: " + conn_hdr +
    "\r\n\r\n" + body
end

def http_error_response(status_line, err_msg, keep_alive)
  http_json_response(status_line, { "ok" => false, "error" => err_msg }, keep_alive)
end
