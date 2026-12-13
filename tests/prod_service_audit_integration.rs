use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "red_prod_audit_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn find_exe(candidates: &[&str]) -> String {
    for &c in candidates {
        if let Ok(out) = Command::new("which").arg(c).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    candidates[0].to_string()
}

#[test]
fn test_prod_edge_service_tls_auth_sqlite_ports_and_sigterm_drain() {
    let dir = TempDir::new("e2e");
    let cert_path = dir.0.join("cert.pem");
    let key_path = dir.0.join("key.pem");
    let slab_path = dir.0.join("prod_edge.red.dust");
    let db_path = dir.0.join("orders.sqlite3");

    let cert_out = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key_path.to_str().unwrap(),
            "-out",
            cert_path.to_str().unwrap(),
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
        ])
        .output()
        .expect("run openssl req");
    assert!(
        cert_out.status.success(),
        "openssl req failed: {}",
        String::from_utf8_lossy(&cert_out.stderr)
    );

    let red_bin = env!("CARGO_BIN_EXE_red");
    let server_rb = repo_path("examples/prod_edge_service/server.rb");
    let ruby_worker = repo_path("workers/ruby_port_worker.rb");
    let py_worker = repo_path("workers/python_port_worker.py");
    let ruby_exe = find_exe(&["ruby"]);
    let python_exe = find_exe(&["python3", "python"]);

    // 1. Pre-build sealed red.dust slab.
    let build_out = Command::new(red_bin)
        .args([
            "build",
            "--slab",
            slab_path.to_str().unwrap(),
            server_rb.to_str().unwrap(),
        ])
        .output()
        .expect("run red build");
    let build_stderr = String::from_utf8_lossy(&build_out.stderr);
    assert!(
        build_out.status.success(),
        "red build failed: {build_stderr}"
    );
    let slab_bytes = std::fs::metadata(&slab_path).expect("slab metadata").len();
    assert!(slab_bytes > 0, "expected non-empty red.dust");

    // 2. Launch warm `red run --serve` with TLS, SQLite, and both CRuby & Python Port pools.
    let ruby_spec = format!("cruby=2:{}:{}", ruby_exe, ruby_worker.to_str().unwrap());
    let py_spec = format!("python=2:{}:{}", python_exe, py_worker.to_str().unwrap());

    let mut child = Command::new(red_bin)
        .args([
            "run",
            "--serve",
            "--slab",
            slab_path.to_str().unwrap(),
            "--workers",
            "4",
            "--port",
            &ruby_spec,
            "--port",
            &py_spec,
            server_rb.to_str().unwrap(),
        ])
        .env("APP_TLS", "1")
        .env("APP_PORT", "0")
        .env("APP_CERT", cert_path.to_str().unwrap())
        .env("APP_KEY", key_path.to_str().unwrap())
        .env("APP_DB", db_path.to_str().unwrap())
        .env("APP_SECRET", "audit-secret-key")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn red run --serve");

    let child_pid = child.id();
    let stdout = child.stdout.take().expect("stdout pipe");
    let stderr = child.stderr.take().expect("stderr pipe");

    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let stderr_buf_bg = Arc::clone(&stderr_buf);
    let stderr_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            stderr_buf_bg.lock().unwrap().push_str(&line);
            line.clear();
        }
    });

    let (port_tx, port_rx) = mpsc::channel::<u16>();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(rest) = line.trim().strip_prefix("READY_PORT=") {
                if let Ok(p) = rest.parse::<u16>() {
                    let _ = port_tx.send(p);
                }
            }
            line.clear();
        }
    });

    let mut guard = ChildGuard(Some(child));

    let port = port_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|e| {
            let err_log = stderr_buf.lock().unwrap().clone();
            panic!("timed out waiting for READY_PORT ({e}); stderr:\n{err_log}");
        });
    assert!(port > 0, "expected valid ephemeral port");

    // Verify warm reload (`cold=0`) across process boundary.
    let deadline = Instant::now() + Duration::from_secs(3);
    while !stderr_buf.lock().unwrap().contains("[red run]") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let boot_stderr = stderr_buf.lock().unwrap().clone();
    assert!(
        boot_stderr.contains("cold=0"),
        "expected warm red.dust reload (cold=0), stderr:\n{boot_stderr}"
    );

    // 3. Drive HTTPS functional + chunked + auth + SQLite + polyglot crash recovery checks.
    let verify_rb = r##"
require "socket"
require "openssl"
require "json"

PORT = __PORT__
SECRET = "audit-secret-key"

def open_tls
  tcp = TCPSocket.new("127.0.0.1", PORT)
  ctx = OpenSSL::SSL::SSLContext.new
  ctx.verify_mode = OpenSSL::SSL::VERIFY_NONE
  ssl = OpenSSL::SSL::SSLSocket.new(tcp, ctx)
  ssl.sync_close = true
  ssl.connect
  ssl
end

def read_http_resp(ssl)
  buf = +""
  until buf.include?("\r\n\r\n")
    buf << ssl.readpartial(4096)
  end
  hdr, rest = buf.split("\r\n\r\n", 2)
  status = hdr.lines.first[/HTTP\/\S+\s+(\d+)/, 1].to_i
  cl = hdr[/Content-Length:\s*(\d+)/i, 1].to_i
  while rest.bytesize < cl
    rest << ssl.readpartial(4096)
  end
  [status, JSON.parse(rest.byteslice(0, cl))]
end

ssl = open_tls

# 1) Keep-Alive GET /health twice on one TLS socket
2.times do
  ssl.write("GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
  st, j = read_http_resp(ssl)
  raise "health failed: #{st} #{j}" unless st == 200 && j["ok"] == true
end

# 2) POST /orders without valid HMAC -> 401
bad_body = JSON.generate({ "sku" => "widget-a", "qty" => 5 })
ssl.write(
  "POST /orders HTTP/1.1\r\nHost: 127.0.0.1\r\n" \
  "X-Signature: deadbeef\r\n" \
  "Content-Length: #{bad_body.bytesize}\r\n\r\n#{bad_body}"
)
st, j = read_http_resp(ssl)
raise "expected 401 on bad hmac, got #{st} #{j}" unless st == 401 && j["ok"] == false

# 3) POST /orders with valid HMAC sent as Transfer-Encoding: chunked split across TLS writes
order_body = JSON.generate({ "sku" => "widget-pro", "qty" => 7 })
sig = OpenSSL::HMAC.hexdigest("SHA256", SECRET, "POST\n/orders\n#{order_body}")
split_i = order_body.bytesize / 2
c1 = order_body.byteslice(0, split_i)
c2 = order_body.byteslice(split_i, order_body.bytesize - split_i)
ssl.write(
  "POST /orders HTTP/1.1\r\nHost: 127.0.0.1\r\n" \
  "X-Signature: #{sig}\r\n" \
  "Transfer-Encoding: chunked\r\n\r\n" \
  "#{c1.bytesize.to_s(16)}\r\n#{c1}\r\n"
)
sleep 0.02
ssl.write("#{c2.bytesize.to_s(16)}\r\n#{c2}\r\n0\r\n\r\n")
st, j = read_http_resp(ssl)
raise "expected 201 on chunked signed POST, got #{st} #{j}" unless st == 201 && j["ok"] == true

# 4) GET /orders -> confirm persisted SQLite row + SHA-256 digest
expected_digest = OpenSSL::Digest::SHA256.hexdigest("widget-pro:7")
ssl.write("GET /orders HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
st, j = read_http_resp(ssl)
raise "GET /orders failed: #{st} #{j}" unless st == 200 && j["orders"].length == 1
row = j["orders"][0]
raise "bad sqlite row: #{row}" unless row["sku"] == "widget-pro" && row["qty"] == 7 && row["digest"] == expected_digest

# 5) Polyglot CRuby & Python Port SHA-256 endpoints
hello_sha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
ssl.write("GET /work/ruby?text=hello HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
st, j = read_http_resp(ssl)
raise "ruby port failed: #{st} #{j}" unless st == 200 && j["runtime"] == "cruby" && j["result"] == hello_sha

ssl.write("GET /work/python?text=hello HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
st, j = read_http_resp(ssl)
raise "python port failed: #{st} #{j}" unless st == 200 && j["runtime"] == "python" && j["result"] == hello_sha

# 6) Crash CRuby worker mid-flight, then verify automatic respawn handles next request
ssl.write("GET /work/crash_ruby HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
st, j = read_http_resp(ssl)
raise "expected 502 on worker crash, got #{st} #{j}" unless st == 502 && j["error"]

rec_sha = OpenSSL::Digest::SHA256.hexdigest("recovered")
ssl.write("GET /work/ruby?text=recovered HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
st, j = read_http_resp(ssl)
raise "recovered ruby port failed: #{st} #{j}" unless st == 200 && j["result"] == rec_sha

ssl.close
puts "HTTPS_E2E_VERIFIED"
"##
    .replace("__PORT__", &port.to_string());

    let cli_out = Command::new(&ruby_exe)
        .args(["-e", &verify_rb])
        .output()
        .expect("run ruby verification client");
    let cli_stdout = String::from_utf8_lossy(&cli_out.stdout);
    let cli_stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        cli_out.status.success() && cli_stdout.contains("HTTPS_E2E_VERIFIED"),
        "HTTPS e2e verification failed:\nstdout={cli_stdout}\nstderr={cli_stderr}\nserver_stderr={}",
        stderr_buf.lock().unwrap()
    );

    // 4. Live SIGTERM graceful drain: open an in-flight /slow TLS request, send SIGTERM,
    // verify new connections fail, in-flight /slow finishes 200 OK, and server exits 0.
    let mut slow_client = Command::new(&ruby_exe)
        .args([
            "-ropenssl",
            "-rsocket",
            "-e",
            &r##"
tcp = TCPSocket.new("127.0.0.1", __PORT__)
ctx = OpenSSL::SSL::SSLContext.new
ctx.verify_mode = OpenSSL::SSL::VERIFY_NONE
ssl = OpenSSL::SSL::SSLSocket.new(tcp, ctx)
ssl.sync_close = true
ssl.connect
ssl.write("GET /slow HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
$stdout.puts("SLOW_SENT")
$stdout.flush
resp = +""
loop do
  begin
    resp << ssl.readpartial(4096)
  rescue EOFError
    break
  end
end
$stdout.print(resp)
ssl.close
"##
            .replace("__PORT__", &port.to_string()),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn slow TLS client");

    let mut slow_stdout = BufReader::new(slow_client.stdout.take().unwrap());
    let mut marker = String::new();
    slow_stdout.read_line(&mut marker).expect("read SLOW_SENT");
    assert!(marker.contains("SLOW_SENT"), "marker={marker}");

    // Give kqueue + actor turn a moment to arm the 200ms send_after timer before SIGTERM.
    thread::sleep(Duration::from_millis(35));

    let kill_status = Command::new("kill")
        .args(["-TERM", &child_pid.to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(kill_status.success(), "kill -TERM failed");

    // Listener should stop accepting right after SIGTERM triggers close_all_listeners.
    thread::sleep(Duration::from_millis(40));
    let mut refused = false;
    for _ in 0..10 {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_err() {
            refused = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        refused,
        "expected listener to reject new connects after SIGTERM"
    );

    let mut slow_resp = String::new();
    slow_stdout
        .read_to_string(&mut slow_resp)
        .expect("read slow TLS response");
    let mut slow_stderr = String::new();
    slow_client
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut slow_stderr)
        .ok();
    let slow_exit = slow_client.wait().expect("wait slow client");
    assert!(
        slow_exit.success()
            && slow_resp.contains("200 OK")
            && slow_resp.contains("\"drained\":true"),
        "slow in-flight TLS failed during SIGTERM drain: exit={slow_exit} resp={slow_resp:?}\nslow_stderr={slow_stderr}\nsrv_stderr={}",
        stderr_buf.lock().unwrap()
    );

    let mut child = guard.0.take().unwrap();
    let srv_exit = child.wait().expect("wait red serve");
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let final_stderr = stderr_buf.lock().unwrap().clone();
    assert!(
        srv_exit.success(),
        "expected red --serve exit 0 after SIGTERM drain, got {srv_exit}; stderr:\n{final_stderr}"
    );
    assert!(
        final_stderr.contains("drained cleanly=true"),
        "expected 'drained cleanly=true' in stderr, got:\n{final_stderr}"
    );
}
