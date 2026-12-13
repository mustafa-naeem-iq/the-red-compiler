use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue, PortPoolConfig,
    RedValue, RED_NIL,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m19_{}_{}_{}", name, std::process::id(), id));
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

fn worker_path(rel: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

fn find_exe(candidates: &[&str]) -> String {
    for &c in candidates {
        if let Ok(out) = std::process::Command::new("which").arg(c).output() {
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
fn test_cruby_port_pool_runs_real_stdlib_and_respawns_after_crash() {
    let dir = TempDir::new("cruby_port");
    let slab = dir.0.join("cruby_port.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let ruby_exe = find_exe(&["ruby"]);
    sys.register_port_pool(PortPoolConfig {
        name: "cruby".to_string(),
        program: ruby_exe,
        args: vec![worker_path("workers/ruby_port_worker.rb")],
        env: Vec::new(),
        pool_size: 1,
        default_timeout_ms: 2000,
        max_restarts: 4,
    })
    .expect("register cruby port pool");

    let src = r#"
def main(state, msg)
  p1 = port_call("cruby", "ping", { ok: true })
  sha = port_call("cruby", "sha256", "abc")
  re = port_call("cruby", "regex_match", { pattern: "id=([0-9]+)", text: "order id=987" })
  crashed = port_call("cruby", "crash", 99)
  p2 = port_call("cruby", "ping", "after_respawn")
  [p1["pid"], p1["ruby"], sha, re[1], crashed["error"], p2["pid"], p2["pong"]]
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(items.len(), 7);
    assert_eq!(
        items[2],
        DetachedValue::Str(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
        )
    );
    assert_eq!(items[3], DetachedValue::Str("987".into()));
    assert_eq!(items[4], DetachedValue::Str("port_eof".into()));
    assert_ne!(items[0], items[5], "expected new respawned OS PID");
    assert_eq!(items[6], DetachedValue::Str("after_respawn".into()));

    let m = sys.port_metrics("cruby").expect("metrics");
    assert_eq!(m.calls, 5);
    assert_eq!(m.crashes, 1);
    assert_eq!(m.restarts, 1);
}

#[test]
fn test_python_port_pool_hard_timeout_kill_and_polyglot_ruby_actor() {
    let dir = TempDir::new("py_port");
    let slab = dir.0.join("py_port.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let py_exe = find_exe(&["python3", "python"]);
    let ruby_exe = find_exe(&["ruby"]);

    sys.register_port_pool(PortPoolConfig {
        name: "python".to_string(),
        program: py_exe,
        args: vec![worker_path("workers/python_port_worker.py")],
        env: Vec::new(),
        pool_size: 1,
        default_timeout_ms: 1500,
        max_restarts: 4,
    })
    .expect("register py pool");
    sys.register_port_pool(PortPoolConfig {
        name: "cruby".to_string(),
        program: ruby_exe,
        args: vec![worker_path("workers/ruby_port_worker.rb")],
        env: Vec::new(),
        pool_size: 1,
        default_timeout_ms: 1500,
        max_restarts: 4,
    })
    .expect("register ruby pool");

    // 1) Synchronous hang test: killed at ~150ms, respawned immediately, next call works.
    let err = sys
        .port_call_sync("python", "hang", &DetachedValue::Imm(RED_NIL), Some(150))
        .expect_err("expected timeout");
    assert_eq!(err, "port_timeout");
    let after = sys
        .port_call_sync("python", "sha256", &DetachedValue::Str("abc".into()), None)
        .expect("recovered python call");
    assert_eq!(
        after,
        DetachedValue::Str(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
        )
    );

    let pm = sys.port_metrics("python").expect("py metrics");
    assert_eq!(pm.timeouts, 1);
    assert_eq!(pm.restarts, 1);

    // 2) Single standalone Red Ruby actor dispatches async calls to BOTH Python and CRuby ports.
    let src = r#"
def collector(state, msg)
  if msg == :start
    port_call_async("cruby", "sha256", "poly", :from_ruby)
    port_call_async("python", "regex_match", { pattern: "ver=([0-9.]+)", text: "ver=3.12" }, :from_py)
    return {}
  end
  tag = msg[0]
  val = msg[1]
  if tag == :from_py
    state[:py] = val[0]
  elsif tag == :from_ruby
    state[:ruby] = val
  end
  state
end

def main(state, msg)
  p = spawn(:collector, {})
  send(p, :start)
  p
end
"#;
    let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
    let pid_val = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");
    let DetachedValue::Imm(raw_pid) = pid_val else {
        panic!("expected pid, got {pid_val:?}");
    };
    let pid = red_compiler::ActorId(RedValue(raw_pid).as_pid().expect("pid"));
    let st = sys.actor_detached_state(pid).expect("collector state");
    let DetachedValue::Map(entries) = st else {
        panic!("expected map state, got {st:?}");
    };
    let k_py = DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("py")).0);
    let k_rb = DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("ruby")).0);
    assert!(entries
        .iter()
        .any(|(k, v)| *k == k_py && *v == DetachedValue::Str("3.12".into())));
    assert!(entries
        .iter()
        .any(|(k, v)| *k == k_rb && matches!(v, DetachedValue::Str(s) if s.len() == 64)));
}

#[test]
fn test_red_http_edge_dispatches_async_to_cruby_port_pool() {
    let dir = TempDir::new("http_port_edge");
    let slab = dir.0.join("edge.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 2000).expect("open");

    let ruby_exe = find_exe(&["ruby"]);
    sys.register_port_pool(PortPoolConfig {
        name: "cruby".to_string(),
        program: ruby_exe,
        args: vec![worker_path("workers/ruby_port_worker.rb")],
        env: Vec::new(),
        pool_size: 2,
        default_timeout_ms: 2000,
        max_restarts: 6,
    })
    .expect("register cruby pool");

    let src = r#"
def on_conn(state, msg)
  if state < 0
    sock_id = -state
    res = msg[1]
    body = JSON.generate(res)
    resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: " +
           body.length.to_s + "\r\nConnection: close\r\n\r\n" + body
    tcp_write(sock_id, resp)
    tcp_close(sock_id)
    return 0
  end

  if msg.nil?
    tcp_close(state)
    return 0
  end

  req = http_parse_request(msg)
  if req["path"] == "/crash_worker"
    port_call_async("cruby", "crash", 42, :done)
    return -state
  end
  q = req["query"]["x"]
  if q.nil?
    q = "default"
  end
  port_call_async("cruby", "sha256", q, :done)
  -state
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

    // Trigger one worker crash mid-flight, then run 8 concurrent valid requests cleanly.
    {
        let mut s = TcpStream::connect(&addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        s.write_all(b"GET /crash_worker HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(
            resp.contains("200 OK") && resp.contains("port_eof"),
            "resp={resp}"
        );
    }

    let mut handles = Vec::new();
    for i in 0..8 {
        let a = addr.clone();
        handles.push(thread::spawn(move || {
            let mut s = TcpStream::connect(&a).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let req = format!("GET /hash?x=abc HTTP/1.1\r\nHost: localhost\r\n\r\n");
            s.write_all(req.as_bytes()).unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            assert!(
                resp.contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
                "worker {i} bad resp: {resp}"
            );
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}
