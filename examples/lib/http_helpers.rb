# Shared HTTP formatting helpers loaded via require_relative

def http_ok(body)
  "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: #{body.length}\r\n\r\n#{body}"
end

def format_sqlite_rows(rows)
  lines = rows.map { |r| "#{r["id"]}:#{r["name"]}:#{r["qty"]}" }
  out = ""
  lines.each { |line| out = out + line + "\n" }
  out
end
