use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue, RedValue, RED_FALSE,
    RED_NIL, RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m20_{}_{}_{}", name, std::process::id(), id));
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

fn as_map(v: &DetachedValue) -> &[(DetachedValue, DetachedValue)] {
    match v {
        DetachedValue::Map(m) => m,
        other => panic!("expected Map, got {other:?}"),
    }
}

fn map_get<'a>(m: &'a [(DetachedValue, DetachedValue)], key: &str) -> &'a DetachedValue {
    m.iter()
        .find_map(|(k, v)| match k {
            DetachedValue::Str(s) if s == key => Some(v),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing key '{key}' in {m:?}"))
}

#[test]
fn test_http_stream_framing_split_headers_large_body_chunked_and_pipelining() {
    let dir = TempDir::new("http_stream");
    let slab = dir.0.join("http_stream.red.dust");
    let sys = ActorSystem::open(&slab, 32, 512 * 1024, 2, 2000).expect("open");

    let src = r#"
def main(state, msg)
  p1 = http_parse_stream(msg["split_hdr_1"])
  p2 = http_parse_stream(msg["split_hdr_1"] + msg["split_hdr_2"])

  l1 = http_parse_stream(msg["large_1"])
  l2 = http_parse_stream(msg["large_1"] + msg["large_2"])

  c1 = http_parse_stream(msg["chunk_1"])
  c2 = http_parse_stream(msg["chunk_1"] + msg["chunk_2"])

  pipe1 = http_parse_stream(msg["pipelined"])
  pipe2 = http_parse_stream(pipe1["remainder"])

  [p1, p2, l1, l2, c1, c2, pipe1, pipe2]
end
"#;

    let large_body = "a".repeat(18_000);
    let large_full = format!(
        "POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18000\r\n\r\n{}",
        large_body
    );
    let large_split_at = 9_100;

    let chunk_full =
        "POST /chunked HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
    let chunk_split_at = chunk_full.len() - 8;

    let pipelined =
        "GET /one?k=1 HTTP/1.1\r\nHost: localhost\r\n\r\nGET /two HTTP/1.1\r\nHost: localhost\r\n\r\n";

    let input = DetachedValue::Map(vec![
        (
            DetachedValue::Str("split_hdr_1".into()),
            DetachedValue::Str("GET /hello HTTP/1.1\r\nHost: local".into()),
        ),
        (
            DetachedValue::Str("split_hdr_2".into()),
            DetachedValue::Str("host\r\n\r\n".into()),
        ),
        (
            DetachedValue::Str("large_1".into()),
            DetachedValue::Str(large_full[..large_split_at].to_string()),
        ),
        (
            DetachedValue::Str("large_2".into()),
            DetachedValue::Str(large_full[large_split_at..].to_string()),
        ),
        (
            DetachedValue::Str("chunk_1".into()),
            DetachedValue::Str(chunk_full[..chunk_split_at].to_string()),
        ),
        (
            DetachedValue::Str("chunk_2".into()),
            DetachedValue::Str(chunk_full[chunk_split_at..].to_string()),
        ),
        (
            DetachedValue::Str("pipelined".into()),
            DetachedValue::Str(pipelined.into()),
        ),
    ]);

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(&sys, &prog, input, Duration::from_secs(5)).expect("run main");

    let DetachedValue::Array(items) = out else {
        panic!("expected array result, got {out:?}");
    };
    assert_eq!(items.len(), 8);

    // 1. Split headers
    let p1 = as_map(&items[0]);
    assert_eq!(map_get(p1, "complete"), &DetachedValue::Imm(RED_FALSE));
    assert_eq!(
        map_get(p1, "consumed"),
        &DetachedValue::Imm(RedValue::from_int(0).0)
    );
    let p2 = as_map(&items[1]);
    assert_eq!(map_get(p2, "complete"), &DetachedValue::Imm(RED_TRUE));
    assert_eq!(map_get(p2, "path"), &DetachedValue::Str("/hello".into()));
    assert_eq!(map_get(p2, "remainder"), &DetachedValue::Str(String::new()));

    // 2. Large Content-Length (>16 KB) split mid-body
    let l1 = as_map(&items[2]);
    assert_eq!(map_get(l1, "complete"), &DetachedValue::Imm(RED_FALSE));
    assert_eq!(
        map_get(l1, "consumed"),
        &DetachedValue::Imm(RedValue::from_int(0).0)
    );
    let l2 = as_map(&items[3]);
    assert_eq!(map_get(l2, "complete"), &DetachedValue::Imm(RED_TRUE));
    assert_eq!(map_get(l2, "body"), &DetachedValue::Str(large_body));
    assert_eq!(map_get(l2, "remainder"), &DetachedValue::Str(String::new()));

    // 3. Transfer-Encoding: chunked split mid-stream
    let c1 = as_map(&items[4]);
    assert_eq!(map_get(c1, "complete"), &DetachedValue::Imm(RED_FALSE));
    let c2 = as_map(&items[5]);
    assert_eq!(map_get(c2, "complete"), &DetachedValue::Imm(RED_TRUE));
    assert_eq!(
        map_get(c2, "body"),
        &DetachedValue::Str("hello world".into())
    );
    assert_eq!(map_get(c2, "remainder"), &DetachedValue::Str(String::new()));

    // 4. Pipelined two-request buffer
    let pipe1 = as_map(&items[6]);
    assert_eq!(map_get(pipe1, "complete"), &DetachedValue::Imm(RED_TRUE));
    assert_eq!(map_get(pipe1, "path"), &DetachedValue::Str("/one".into()));
    let pipe2 = as_map(&items[7]);
    assert_eq!(map_get(pipe2, "complete"), &DetachedValue::Imm(RED_TRUE));
    assert_eq!(map_get(pipe2, "path"), &DetachedValue::Str("/two".into()));
    assert_eq!(
        map_get(pipe2, "remainder"),
        &DetachedValue::Str(String::new())
    );
}

#[test]
fn test_tls_https_server_on_kqueue_with_self_signed_cert() {
    let dir = TempDir::new("tls_server");
    let cert_path = dir.0.join("cert.pem");
    let key_path = dir.0.join("key.pem");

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
        .expect("invoke openssl req");
    assert!(
        cert_out.status.success(),
        "openssl req failed: {}",
        String::from_utf8_lossy(&cert_out.stderr)
    );

    let slab = dir.0.join("tls_srv.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let src = format!(
        r#"
def on_conn(state, msg)
  if msg.nil?
    tcp_close(state)
    return 0
  end

  req = http_parse_stream(msg)
  if !req["complete"]
    return state
  end

  body = "tls:" + req["path"]
  resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: " +
         body.length.to_s + "\r\nConnection: keep-alive\r\n\r\n" + body
  tcp_write(state, resp)
  state
end

def main(state, msg)
  sock = tls_listen(0, "{cert}", "{key}", :on_conn)
  tcp_local_port(sock)
end
"#,
        cert = cert_path.to_str().unwrap().replace('\\', "\\\\"),
        key = key_path.to_str().unwrap().replace('\\', "\\\\"),
    );

    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run main");
    let DetachedValue::Imm(raw_port) = out else {
        panic!("expected port int, got {out:?}");
    };
    let port = RedValue(raw_port).as_int().expect("port") as u16;
    assert!(port > 0, "expected bound ephemeral TLS port, got {port}");

    // Drive 5 HTTPS Keep-Alive requests on one TLS connection via Ruby's OpenSSL client.
    let client_rb = format!(
        r#"
require "socket"
require "openssl"

tcp = TCPSocket.new("127.0.0.1", {port})
ctx = OpenSSL::SSL::SSLContext.new
ctx.verify_mode = OpenSSL::SSL::VERIFY_NONE
ssl = OpenSSL::SSL::SSLSocket.new(tcp, ctx)
ssl.sync_close = true
ssl.connect

5.times do |i|
  ssl.write("GET /item_" + i.to_s + " HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
  buf = +""
  until buf.include?("\r\n\r\n")
    buf << ssl.readpartial(4096)
  end
  hdr, rest = buf.split("\r\n\r\n", 2)
  len = hdr[/Content-Length:\s*(\d+)/i, 1].to_i
  while rest.bytesize < len
    rest << ssl.readpartial(4096)
  end
  body = rest.byteslice(0, len)
  expected = "tls:/item_" + i.to_s
  raise "mismatch at " + i.to_s + ": got " + body.inspect unless body == expected
end

ssl.close
puts "ALL_5_TLS_KEEPALIVE_OK"
"#
    );

    let cli_out = Command::new("ruby")
        .args(["-e", &client_rb])
        .output()
        .expect("run ruby openssl client");
    let stdout = String::from_utf8_lossy(&cli_out.stdout);
    let stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        cli_out.status.success() && stdout.contains("ALL_5_TLS_KEEPALIVE_OK"),
        "HTTPS client failed:\nstdout={stdout}\nstderr={stderr}"
    );
}

#[test]
fn test_graceful_sigterm_drain_stops_accepting_and_finishes_inflight() {
    let dir = TempDir::new("graceful_drain");
    let slab = dir.0.join("drain.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let src = r#"
def on_conn(state, msg)
  if msg.nil?
    tcp_close(state)
    return 0
  end

  if msg == "finish"
    body = "drained"
    resp = "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n" + body
    tcp_write(state, resp)
    tcp_close(state)
    return 0
  end

  req = http_parse_stream(msg)
  if req["complete"]
    send_after(self_pid, 150, "finish")
  end
  state
end

def main(state, msg)
  sock = tcp_listen(0, :on_conn)
  tcp_local_port(sock)
end
"#;

    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run main");
    let DetachedValue::Imm(raw_port) = out else {
        panic!("expected port int, got {out:?}");
    };
    let port = RedValue(raw_port).as_int().expect("port") as u16;
    let addr = format!("127.0.0.1:{port}");

    // Open an in-flight connection whose handler waits 150ms via send_after before responding.
    let mut inflight = TcpStream::connect(&addr).expect("connect inflight");
    inflight
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set timeout");
    inflight
        .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .expect("write inflight");

    thread::sleep(Duration::from_millis(30));

    let sys_ref = Arc::clone(&sys);
    let drain_handle = thread::spawn(move || sys_ref.graceful_shutdown(Duration::from_secs(3)));

    thread::sleep(Duration::from_millis(25));

    // New connections must be refused immediately after listeners are closed.
    assert!(
        TcpStream::connect(&addr).is_err(),
        "listener should reject new connections during graceful drain"
    );

    // Existing in-flight request must finish cleanly before drain completes.
    let mut resp = String::new();
    inflight.read_to_string(&mut resp).expect("read inflight");
    assert!(
        resp.contains("200 OK") && resp.contains("drained"),
        "expected drained response, got {resp:?}"
    );

    let drained = drain_handle.join().expect("join drain");
    assert!(drained, "expected graceful_shutdown to drain cleanly");
}
